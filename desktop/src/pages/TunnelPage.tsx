import { type FormEvent, useCallback, useEffect, useRef, useState } from 'react';
import {
  AlertTriangle,
  Check,
  ChevronDown,
  Copy,
  ExternalLink,
  KeyRound,
  Lock,
  OctagonX,
  Pencil,
  Plus,
  RefreshCw,
  ScrollText,
  Server,
  ShieldAlert,
  Trash2,
  X,
} from 'lucide-react';
import { openExternalUrl } from '../api/client';
import {
  ALLOWED_FUNNEL_PORTS,
  MAX_AUDIT_LOGS,
  clearTunnelAuditLogs,
  emergencyStopTunnel,
  generateTunnelBearerToken,
  getTunnelState,
  isTauriDesktop,
  normalizePathPrefix,
  revokeTunnelBearerToken,
  rotateTunnelBearerToken,
  saveTunnelRoutes,
  setTunnelEnabled,
  setTunnelPublicPort,
  startRemoteMcpGateway,
  startTunnelLogin,
  stopRemoteMcpGateway,
  type TunnelAuthMode,
  type TunnelLoginState,
  type TunnelPublicPort,
  type TunnelRouteRule,
  type TunnelStateDto,
  updateTunnelMcpConfig,
  validateRouteDraft,
} from '../api/tunnel';
import { usePresence } from '../hooks/usePresence';
import { copyText } from '../utils/clipboard';

interface TunnelPageProps {
  navCollapsed: boolean;
  onNotify: (msg: string) => void;
  /** External sync counter bumped when the sidebar service menu toggles `uc-tsnet`. */
  syncSeq?: number;
  /** Callback to refresh the sidebar service menu whenever tunnel state changes on this page. */
  onTunnelStateChange?: () => void;
}

interface RouteDraft {
  id: string | null;
  name: string;
  publicPort: TunnelPublicPort;
  pathPrefix: string;
  targetUrl: string;
  stripPrefix: boolean;
  authMode: TunnelAuthMode;
  enabled: boolean;
  isPresetMcp: boolean;
}

const LOGIN_STATUS_LABEL: Record<TunnelLoginState, string> = {
  logged_out: '未登录',
  needs_login: '待登录',
  running: '已连接',
  stopped: '已停止',
  error: '异常',
};

const LOGIN_DOT_CLASS: Record<TunnelLoginState, string> = {
  logged_out: 'status-dot',
  needs_login: 'status-dot warn',
  running: 'status-dot online',
  stopped: 'status-dot',
  error: 'status-dot error',
};

const AUTH_MODE_LABEL: Record<TunnelAuthMode, string> = {
  oauth2: 'OAuth 2.1',
  bearer: 'Bearer',
  none: '无鉴权',
};

const AUDIT_AUTH_LABEL: Record<'pass' | 'deny' | 'none', string> = {
  pass: '通过',
  deny: '拒绝',
  none: '无',
};

function formatAuditTime(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const hh = String(d.getHours()).padStart(2, '0');
  const mm = String(d.getMinutes()).padStart(2, '0');
  const ss = String(d.getSeconds()).padStart(2, '0');
  return `${hh}:${mm}:${ss}`;
}

function ToggleSwitch({
  checked,
  disabled,
  label,
  onToggle,
}: {
  checked: boolean;
  disabled?: boolean;
  label: string;
  onToggle: () => void;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={onToggle}
      style={{
        width: 34,
        height: 18,
        borderRadius: 'var(--radius-pill)',
        background: checked ? 'var(--accent-green)' : 'var(--surface-track)',
        border: '1px solid var(--border-glass)',
        position: 'relative',
        padding: 0,
        flexShrink: 0,
        opacity: disabled ? 0.5 : 1,
        cursor: disabled ? 'not-allowed' : 'pointer',
      }}
    >
      <span
        aria-hidden="true"
        style={{
          position: 'absolute',
          top: 2,
          left: checked ? 17 : 2,
          width: 12,
          height: 12,
          borderRadius: 'var(--radius-pill)',
          background: 'var(--accent-white)',
          transition: 'left 0.16s var(--ease-smooth)',
        }}
      />
    </button>
  );
}

interface SelectOption<T extends string | number> {
  value: T;
  label: string;
}

function UcGlassSelect<T extends string | number>({
  value,
  options,
  ariaLabel,
  mono = false,
  minWidth = 104,
  onChange,
}: {
  value: T;
  options: Array<SelectOption<T>>;
  ariaLabel: string;
  mono?: boolean;
  minWidth?: number;
  onChange: (next: T) => void;
}) {
  const [open, setOpen] = useState(false);
  const wrapRef = useRef<HTMLDivElement | null>(null);
  const menuPresence = usePresence(open, 140);
  const selected = options.find((o) => o.value === value) ?? options[0];

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.stopPropagation();
        setOpen(false);
      }
    };
    window.addEventListener('mousedown', onDown);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('mousedown', onDown);
      window.removeEventListener('keydown', onKey);
    };
  }, [open]);

  return (
    <div ref={wrapRef} style={{ position: 'relative', minWidth }}>
      <button
        type="button"
        aria-label={ariaLabel}
        aria-haspopup="listbox"
        aria-expanded={open}
        className={mono ? 'mono' : undefined}
        onClick={() => setOpen((v) => !v)}
        style={{
          width: '100%',
          height: 32,
          padding: '0 10px',
          borderRadius: 'var(--radius-control)',
          background: 'var(--surface-input)',
          border: open ? '1px solid var(--border-strong)' : '1px solid var(--border-glass)',
          color: 'var(--text-primary)',
          fontSize: 12,
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: 8,
          cursor: 'pointer',
          transition: 'border-color 0.16s var(--ease-smooth)',
        }}
      >
        <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
          {selected?.label ?? String(value)}
        </span>
        <ChevronDown
          size={13}
          style={{
            flexShrink: 0,
            color: 'var(--text-muted)',
            transform: open ? 'rotate(180deg)' : 'rotate(0deg)',
            transition: 'transform 0.16s var(--ease-smooth)',
          }}
        />
      </button>

      {menuPresence.present && (
        <div
          className="glass-island-strong uc-menu-pop"
          data-closing={menuPresence.closing || undefined}
          role="listbox"
          aria-label={ariaLabel}
          style={{
            position: 'absolute',
            top: 'calc(100% + 6px)',
            left: 0,
            right: 0,
            minWidth: '100%',
            padding: 4,
            borderRadius: 'var(--radius-control)',
            zIndex: 40,
            display: 'flex',
            flexDirection: 'column',
            gap: 2,
            boxShadow: 'var(--modal-shadow)',
          }}
        >
          {options.map((opt) => {
            const active = opt.value === value;
            return (
              <button
                key={String(opt.value)}
                type="button"
                role="option"
                aria-selected={active}
                className={mono ? 'mono' : undefined}
                onClick={() => {
                  onChange(opt.value);
                  setOpen(false);
                }}
                style={{
                  width: '100%',
                  padding: '6px 8px',
                  border: 'none',
                  borderRadius: 'calc(var(--radius-control) - 3px)',
                  background: active ? 'var(--surface-selected, rgba(255,255,255,0.09))' : 'transparent',
                  color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                  fontWeight: active ? 600 : 400,
                  fontSize: 12,
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: 6,
                  cursor: 'pointer',
                  textAlign: 'left',
                  transition: 'background 0.14s var(--ease-smooth), color 0.14s var(--ease-smooth)',
                }}
              >
                <span>{opt.label}</span>
                {active && <Check size={12} style={{ flexShrink: 0, color: 'var(--accent-green)' }} />}
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}

export function TunnelPage({
  navCollapsed,
  onNotify,
  syncSeq = 0,
  onTunnelStateChange,
}: TunnelPageProps) {
  const desktopAvailable = isTauriDesktop();
  const [state, setState] = useState<TunnelStateDto | null>(null);
  const [busy, setBusy] = useState(false);
  const [copiedFqdn, setCopiedFqdn] = useState(false);
  const [freshToken, setFreshToken] = useState<string | null>(null);
  const [copiedToken, setCopiedToken] = useState(false);
  const [freshMaintToken, setFreshMaintToken] = useState<string | null>(null);
  const [copiedMaintToken, setCopiedMaintToken] = useState(false);

  const [editorOpen, setEditorOpen] = useState(false);
  const [draft, setDraft] = useState<RouteDraft | null>(null);
  const [draftError, setDraftError] = useState<string | null>(null);
  const [confirmNoneRule, setConfirmNoneRule] = useState<RouteDraft | null>(null);

  const [auditOpen, setAuditOpen] = useState(false);

  const editorPresence = usePresence(editorOpen && draft ? draft : null, 175);
  const confirmNonePresence = usePresence(confirmNoneRule, 165);
  const auditPresence = usePresence(auditOpen, 175);

  const loadState = useCallback(async () => {
    try {
      const next = await getTunnelState();
      setState(next);
    } catch (e) {
      onNotify(`读取隧道状态失败：${e instanceof Error ? e.message : String(e)}`);
    }
  }, [onNotify]);

  useEffect(() => {
    void loadState();
  }, [loadState, syncSeq]);

  useEffect(() => {
    if (!editorOpen && !confirmNoneRule && !auditOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      if (confirmNoneRule) {
        setConfirmNoneRule(null);
      } else if (editorOpen) {
        setEditorOpen(false);
      } else if (auditOpen) {
        setAuditOpen(false);
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [auditOpen, confirmNoneRule, editorOpen]);

  const handleToggleGlobal = useCallback(async () => {
    if (!state || busy) return;
    setBusy(true);
    try {
      const next = await setTunnelEnabled(!state.enabled);
      setState(next);
      onTunnelStateChange?.();
      onNotify(next.enabled ? '已开启公网隧道' : '已关闭公网隧道');
    } catch (e) {
      onNotify(`操作失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusy(false);
    }
  }, [busy, onNotify, onTunnelStateChange, state]);

  const handleEmergencyStop = useCallback(async () => {
    if (busy) return;
    setBusy(true);
    try {
      const next = await emergencyStopTunnel();
      setState(next);
      onTunnelStateChange?.();
      onNotify('已急停，外部监听已断开');
    } catch (e) {
      onNotify(`急停失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusy(false);
    }
  }, [busy, onNotify, onTunnelStateChange]);

  const handleSelectPort = useCallback(async (port: TunnelPublicPort) => {
    if (!state || busy || state.publicPort === port) return;
    setBusy(true);
    try {
      const next = await setTunnelPublicPort(port);
      setState(next);
      onTunnelStateChange?.();
      onNotify(`Funnel 端口已切至 ${port}`);
    } catch (e) {
      onNotify(`切换端口失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusy(false);
    }
  }, [busy, onNotify, onTunnelStateChange, state]);

  const handleOpenAuth = useCallback(async () => {
    if (!state || busy) return;
    let url = state.authUrl;
    if (!url) {
      setBusy(true);
      try {
        const next = await startTunnelLogin();
        setState(next);
        onTunnelStateChange?.();
        url = next.authUrl;
      } catch (e) {
        onNotify(`获取登录链接失败：${e instanceof Error ? e.message : String(e)}`);
        return;
      } finally {
        setBusy(false);
      }
    }
    if (!url) return;
    const ok = await openExternalUrl(url);
    if (!ok) {
      window.open(url, '_blank', 'noopener,noreferrer');
    }
  }, [busy, onNotify, onTunnelStateChange, state]);

  const handleCopyFqdn = useCallback(async () => {
    if (!state?.fqdn) return;
    try {
      await copyText(`https://${state.fqdn}`);
      setCopiedFqdn(true);
      window.setTimeout(() => setCopiedFqdn(false), 1600);
      onNotify('已复制域名');
    } catch {
      onNotify('复制失败');
    }
  }, [onNotify, state?.fqdn]);

  const openNewRoute = (preset?: 'mcp' | 'local') => {
    const port = state?.publicPort ?? 443;
    setDraftError(null);
    if (preset === 'mcp') {
      setDraft({
        id: null,
        name: 'UC 远程 MCP',
        publicPort: port,
        pathPrefix: '/mcp',
        targetUrl: `http://127.0.0.1:${state?.mcp.localPort ?? 19399}`,
        stripPrefix: false,
        authMode: 'oauth2',
        enabled: false,
        isPresetMcp: true,
      });
    } else {
      setDraft({
        id: null,
        name: preset === 'local' ? '本地调试' : '',
        publicPort: port,
        pathPrefix: preset === 'local' ? '/dev' : '/',
        targetUrl: 'http://127.0.0.1:3000',
        stripPrefix: true,
        authMode: 'bearer',
        enabled: false,
        isPresetMcp: false,
      });
    }
    setEditorOpen(true);
  };

  const openEditRoute = (rule: TunnelRouteRule) => {
    setDraftError(null);
    setDraft({
      id: rule.id,
      name: rule.name,
      publicPort: rule.publicPort,
      pathPrefix: rule.pathPrefix,
      targetUrl: rule.targetUrl,
      stripPrefix: rule.stripPrefix,
      authMode: rule.authMode,
      enabled: rule.enabled,
      isPresetMcp: Boolean(rule.isPresetMcp),
    });
    setEditorOpen(true);
  };

  const commitRouteDraft = useCallback(async (toSave: RouteDraft) => {
    if (!state) return;
    const rule: TunnelRouteRule = {
      id: toSave.id ?? `route-${Date.now()}`,
      name: toSave.name.trim(),
      publicPort: toSave.publicPort,
      pathPrefix: normalizePathPrefix(toSave.pathPrefix),
      targetUrl: toSave.targetUrl.trim(),
      stripPrefix: toSave.stripPrefix,
      authMode: toSave.authMode,
      enabled: toSave.enabled,
      isPresetMcp: toSave.isPresetMcp || undefined,
    };
    const nextRoutes = toSave.id
      ? state.routes.map((r) => (r.id === toSave.id ? rule : r))
      : [...state.routes, rule];
    setBusy(true);
    try {
      const next = await saveTunnelRoutes(nextRoutes);
      setState(next);
      onTunnelStateChange?.();
      setEditorOpen(false);
      setConfirmNoneRule(null);
      setDraft(null);
      onNotify(toSave.id ? '已更新规则' : '已新增规则');
    } catch (e) {
      onNotify(`保存失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusy(false);
    }
  }, [onNotify, onTunnelStateChange, state]);

  const handleSubmitDraft = (e: FormEvent) => {
    e.preventDefault();
    if (!draft) return;
    const err = validateRouteDraft(draft);
    if (err) {
      setDraftError(err);
      return;
    }
    setDraftError(null);
    if (draft.authMode === 'none' && !draft.isPresetMcp) {
      setConfirmNoneRule(draft);
      return;
    }
    void commitRouteDraft(draft);
  };

  const handleToggleRoute = useCallback(async (id: string) => {
    if (!state || busy) return;
    const nextRoutes = state.routes.map((r) => (r.id === id ? { ...r, enabled: !r.enabled } : r));
    setBusy(true);
    try {
      const next = await saveTunnelRoutes(nextRoutes);
      setState(next);
      onTunnelStateChange?.();
    } catch (e) {
      onNotify(`更新失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusy(false);
    }
  }, [busy, onNotify, onTunnelStateChange, state]);

  const handleDeleteRoute = useCallback(async (id: string) => {
    if (!state || busy) return;
    const nextRoutes = state.routes.filter((r) => r.id !== id);
    setBusy(true);
    try {
      const next = await saveTunnelRoutes(nextRoutes);
      setState(next);
      onTunnelStateChange?.();
      onNotify('已删除规则');
    } catch (e) {
      onNotify(`删除失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusy(false);
    }
  }, [busy, onNotify, onTunnelStateChange, state]);

  const handleToggleMcpGateway = useCallback(async () => {
    if (!state || busy) return;
    setBusy(true);
    try {
      const next = state.mcp.running
        ? await stopRemoteMcpGateway()
        : await startRemoteMcpGateway();
      setState(next);
      onNotify(next.mcp.running ? `已启动远程 MCP 网关（${next.mcp.bindAddr}）` : '已停止远程 MCP 网关');
    } catch (e) {
      onNotify(`网关操作失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusy(false);
    }
  }, [busy, onNotify, state]);

  const handleToggleMcpToolkit = useCallback(async (key: 'standardToolkit' | 'maintToolkit') => {
    if (!state || busy) return;
    setBusy(true);
    try {
      const next = await updateTunnelMcpConfig({ [key]: !state.mcp[key] });
      setState(next);
      onNotify(next.mcp.running ? '已更新并热生效 MCP 工具包' : '已保存配置（网关未启动）');
    } catch (e) {
      onNotify(`更新失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusy(false);
    }
  }, [busy, onNotify, state]);

  const handleGenerateToken = useCallback(async (kind: 'standard' | 'maint' = 'standard') => {
    if (busy) return;
    setBusy(true);
    try {
      const { state: next, token } = await generateTunnelBearerToken(kind);
      setState(next);
      if (kind === 'maint') {
        setFreshMaintToken(token);
        setCopiedMaintToken(false);
        onNotify('已生成维护专用 Bearer Token');
      } else {
        setFreshToken(token);
        setCopiedToken(false);
        onNotify('已生成标准 Bearer Token');
      }
    } catch (e) {
      onNotify(`生成失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusy(false);
    }
  }, [busy, onNotify]);

  const handleRotateToken = useCallback(async (kind: 'standard' | 'maint' = 'standard') => {
    if (busy) return;
    setBusy(true);
    try {
      const { state: next, token } = await rotateTunnelBearerToken(kind);
      setState(next);
      if (kind === 'maint') {
        setFreshMaintToken(token);
        setCopiedMaintToken(false);
        onNotify('已轮换维护专用 Bearer Token');
      } else {
        setFreshToken(token);
        setCopiedToken(false);
        onNotify('已轮换标准 Bearer Token');
      }
    } catch (e) {
      onNotify(`轮换失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusy(false);
    }
  }, [busy, onNotify]);

  const handleRevokeToken = useCallback(async (kind: 'standard' | 'maint' = 'standard') => {
    if (busy) return;
    setBusy(true);
    try {
      const next = await revokeTunnelBearerToken(kind);
      setState(next);
      if (kind === 'maint') {
        setFreshMaintToken(null);
        setCopiedMaintToken(false);
        onNotify('已吊销维护专用 Bearer Token');
      } else {
        setFreshToken(null);
        setCopiedToken(false);
        onNotify('已吊销标准 Bearer Token');
      }
    } catch (e) {
      onNotify(`吊销失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusy(false);
    }
  }, [busy, onNotify]);

  const handleCopyToken = useCallback(async (kind: 'standard' | 'maint' = 'standard') => {
    const val = kind === 'maint' ? freshMaintToken : freshToken;
    if (!val) return;
    try {
      await copyText(val);
      if (kind === 'maint') {
        setCopiedMaintToken(true);
        window.setTimeout(() => setCopiedMaintToken(false), 1600);
      } else {
        setCopiedToken(true);
        window.setTimeout(() => setCopiedToken(false), 1600);
      }
      onNotify('已复制 Bearer Token');
    } catch {
      onNotify('复制失败');
    }
  }, [freshMaintToken, freshToken, onNotify]);

  const handleClearAudit = useCallback(async () => {
    if (busy) return;
    setBusy(true);
    try {
      const next = await clearTunnelAuditLogs();
      setState(next);
      onNotify('已清空审计日志');
    } catch (e) {
      onNotify(`清空失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusy(false);
    }
  }, [busy, onNotify]);

  const isPreview = !desktopAvailable || Boolean(state?.previewMode);
  const auditLogs = state?.auditLogs ?? [];

  return (
    <section
      aria-label="公网隧道"
      style={{
        position: 'fixed',
        top: 48,
        right: 16,
        bottom: 16,
        left: navCollapsed ? 92 : 240,
        zIndex: 'var(--z-page)',
        display: 'flex',
        flexDirection: 'column',
        gap: 12,
        minWidth: 0,
        transition: 'left 0.26s var(--spring)',
      }}
    >
      {/* Top Status & Emergency Stop Island */}
      <div
        className="glass-island enter-top"
        style={{
          position: 'relative',
          zIndex: 'var(--z-page-sticky)',
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: 12,
          padding: '12px 16px',
          borderRadius: 'var(--radius-island)',
          flexWrap: 'wrap',
        }}
      >
        <div style={{ display: 'flex', alignItems: 'center', gap: 14, minWidth: 0, flexWrap: 'wrap' }}>
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <ToggleSwitch
              checked={Boolean(state?.enabled)}
              disabled={!state || busy}
              label="公网隧道总开关"
              onToggle={() => void handleToggleGlobal()}
            />
            <span style={{ fontSize: 13.5, fontWeight: 600, color: 'var(--text-primary)' }}>
              公网隧道
            </span>
          </div>

          <div
            style={{
              width: 1,
              height: 16,
              background: 'var(--hairline)',
            }}
            aria-hidden="true"
          />

          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
            <span
              className={state ? LOGIN_DOT_CLASS[state.loginState] : 'status-dot'}
              aria-hidden="true"
            />
            <span style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>
              {state ? LOGIN_STATUS_LABEL[state.loginState] : '读取中'}
            </span>
            <button
              type="button"
              className="ghost-btn"
              disabled={!state || busy}
              onClick={() => void handleOpenAuth()}
              style={{
                height: 26,
                padding: '0 9px',
                borderRadius: 'var(--radius-control)',
                display: 'inline-flex',
                alignItems: 'center',
                gap: 5,
                fontSize: 12,
              }}
            >
              <ExternalLink size={12} />
              AuthURL
            </button>
          </div>

          {state?.fqdn && (
            <div
              style={{
                display: 'inline-flex',
                alignItems: 'center',
                gap: 6,
                height: 28,
                padding: '0 6px 0 10px',
                borderRadius: 'var(--radius-control)',
                background: 'var(--surface-input)',
                border: '1px solid var(--border-glass)',
                maxWidth: 290,
              }}
            >
              <span
                className="mono"
                title={`https://${state.fqdn}`}
                style={{
                  fontSize: 11.5,
                  color: 'var(--text-primary)',
                  overflow: 'hidden',
                  textOverflow: 'ellipsis',
                  whiteSpace: 'nowrap',
                }}
              >
                https://{state.fqdn}
              </span>
              <button
                type="button"
                className="icon-btn"
                title="复制域名"
                aria-label="复制域名"
                onClick={() => void handleCopyFqdn()}
                style={{ width: 22, height: 22, flexShrink: 0 }}
              >
                {copiedFqdn ? <Check size={12} style={{ color: 'var(--accent-green)' }} /> : <Copy size={12} />}
              </button>
            </div>
          )}

          {isPreview && (
            <span
              className="mono"
              style={{
                fontSize: 11,
                color: 'var(--text-muted)',
                padding: '2px 8px',
                borderRadius: 'var(--radius-pill)',
                background: 'var(--surface-chip)',
                border: '1px solid var(--border-glass)',
              }}
            >
              预览
            </span>
          )}
        </div>

        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <button
            type="button"
            className="ghost-btn"
            onClick={() => setAuditOpen((v) => !v)}
            aria-expanded={auditOpen}
            style={{
              height: 32,
              padding: '0 11px',
              borderRadius: 'var(--radius-control)',
              display: 'inline-flex',
              alignItems: 'center',
              gap: 6,
              fontSize: 12,
            }}
          >
            <ScrollText size={13.5} />
            审计
            <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
              {auditLogs.length}
            </span>
          </button>

          <button
            type="button"
            disabled={busy || !state}
            onClick={() => void handleEmergencyStop()}
            style={{
              height: 32,
              padding: '0 13px',
              borderRadius: 'var(--radius-control)',
              display: 'inline-flex',
              alignItems: 'center',
              gap: 6,
              fontSize: 12.5,
              fontWeight: 600,
              color: 'var(--text-danger-strong)',
              background: 'var(--accent-red-bg)',
              border: '1px solid var(--accent-red-border)',
              cursor: busy || !state ? 'not-allowed' : 'pointer',
              opacity: busy || !state ? 0.55 : 1,
            }}
          >
            <OctagonX size={14} />
            急停
          </button>
        </div>
      </div>

      {/* Main Two-Column Content */}
      <div
        style={{
          flex: 1,
          minHeight: 0,
          display: 'grid',
          gridTemplateColumns: 'minmax(0, 1.45fr) minmax(300px, 0.95fr)',
          gap: 12,
        }}
      >
        {/* Left: Funnel Port & Route Rules */}
        <div
          className="glass-island enter-left"
          style={{
            minHeight: 0,
            borderRadius: 'var(--radius-island)',
            padding: 16,
            display: 'flex',
            flexDirection: 'column',
            gap: 12,
          }}
        >
          <div
            style={{
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: 10,
              flexWrap: 'wrap',
            }}
          >
            <div style={{ display: 'inline-flex', alignItems: 'center', gap: 10 }}>
              <span style={{ fontSize: 13, fontWeight: 600, color: 'var(--text-primary)' }}>
                路由规则
              </span>
              <div className="segmented" role="group" aria-label="Funnel 端口">
                {ALLOWED_FUNNEL_PORTS.map((port) => {
                  const active = state?.publicPort === port;
                  return (
                    <button
                      key={port}
                      type="button"
                      className={`segmented-btn mono${active ? ' active' : ''}`}
                      disabled={busy || !state}
                      onClick={() => void handleSelectPort(port)}
                      style={{ fontSize: 11.5, padding: '3px 9px' }}
                    >
                      {port}
                    </button>
                  );
                })}
              </div>
            </div>

            <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <button
                type="button"
                className="ghost-btn"
                disabled={!state}
                onClick={() => openNewRoute('mcp')}
                style={{
                  height: 28,
                  padding: '0 9px',
                  borderRadius: 'var(--radius-control)',
                  fontSize: 12,
                }}
              >
                MCP 预设
              </button>
              <button
                type="button"
                className="ghost-btn"
                disabled={!state}
                onClick={() => openNewRoute('local')}
                style={{
                  height: 28,
                  padding: '0 9px',
                  borderRadius: 'var(--radius-control)',
                  fontSize: 12,
                }}
              >
                本地模板
              </button>
              <button
                type="button"
                className="primary-btn"
                disabled={!state}
                onClick={() => openNewRoute()}
                style={{
                  height: 28,
                  padding: '0 10px',
                  borderRadius: 'var(--radius-control)',
                  display: 'inline-flex',
                  alignItems: 'center',
                  gap: 4,
                  fontSize: 12,
                }}
              >
                <Plus size={13} />
                新增
              </button>
            </div>
          </div>

          <div className="hairline" />

          <div
            style={{
              flex: 1,
              minHeight: 0,
              overflowY: 'auto',
              display: 'flex',
              flexDirection: 'column',
              gap: 8,
            }}
          >
            {!state || state.routes.length === 0 ? (
              <div
                style={{
                  padding: '32px 12px',
                  textAlign: 'center',
                  fontSize: 12.5,
                  color: 'var(--text-muted)',
                }}
              >
                暂无路由规则
              </div>
            ) : (
              state.routes.map((rule) => (
                <div
                  key={rule.id}
                  style={{
                    display: 'grid',
                    gridTemplateColumns: 'auto minmax(0, 1fr) auto',
                    alignItems: 'center',
                    gap: 12,
                    padding: '10px 12px',
                    borderRadius: 'var(--radius-card)',
                    background: 'var(--surface-subtle)',
                    border: '1px solid var(--border-glass)',
                  }}
                >
                  <ToggleSwitch
                    checked={rule.enabled}
                    disabled={busy}
                    label={`启用 ${rule.name}`}
                    onToggle={() => void handleToggleRoute(rule.id)}
                  />

                  <div style={{ minWidth: 0, display: 'flex', flexDirection: 'column', gap: 3 }}>
                    <div style={{ display: 'flex', alignItems: 'center', gap: 8, minWidth: 0 }}>
                      <span
                        style={{
                          fontSize: 13,
                          fontWeight: 500,
                          color: 'var(--text-primary)',
                          overflow: 'hidden',
                          textOverflow: 'ellipsis',
                          whiteSpace: 'nowrap',
                        }}
                      >
                        {rule.name}
                      </span>
                      <span
                        className="mono"
                        style={{
                          fontSize: 11,
                          color: rule.authMode === 'none' ? 'var(--accent-amber)' : 'var(--text-secondary)',
                          padding: '1px 7px',
                          borderRadius: 'var(--radius-pill)',
                          background: rule.authMode === 'none' ? 'var(--accent-amber-soft)' : 'var(--surface-chip)',
                          border: '1px solid var(--border-glass)',
                          flexShrink: 0,
                        }}
                      >
                        {AUTH_MODE_LABEL[rule.authMode]}
                      </span>
                      {rule.stripPrefix && (
                        <span
                          className="mono"
                          style={{
                            fontSize: 10.5,
                            color: 'var(--text-muted)',
                            flexShrink: 0,
                          }}
                        >
                          strip
                        </span>
                      )}
                    </div>

                    <div
                      className="mono"
                      style={{
                        fontSize: 11.5,
                        color: 'var(--text-muted)',
                        overflow: 'hidden',
                        textOverflow: 'ellipsis',
                        whiteSpace: 'nowrap',
                      }}
                    >
                      :{rule.publicPort}{rule.pathPrefix} → {rule.targetUrl}
                    </div>
                  </div>

                  <div style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
                    <button
                      type="button"
                      className="icon-btn"
                      title="编辑"
                      aria-label={`编辑 ${rule.name}`}
                      onClick={() => openEditRoute(rule)}
                    >
                      <Pencil size={13.5} />
                    </button>
                    <button
                      type="button"
                      className="icon-btn"
                      title="删除"
                      aria-label={`删除 ${rule.name}`}
                      disabled={busy}
                      onClick={() => void handleDeleteRoute(rule.id)}
                    >
                      <Trash2 size={13.5} />
                    </button>
                  </div>
                </div>
              ))
            )}
          </div>
        </div>

        {/* Right: Remote /mcp Gateway */}
        <div
          className="glass-island enter-right"
          style={{
            minHeight: 0,
            borderRadius: 'var(--radius-island)',
            padding: 16,
            display: 'flex',
            flexDirection: 'column',
            gap: 14,
            overflowY: 'auto',
          }}
        >
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
            <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
              <Server size={15} style={{ color: 'var(--text-secondary)' }} />
              <span style={{ fontSize: 13, fontWeight: 600, color: 'var(--text-primary)' }}>
                远程 /mcp 网关
              </span>
              <span
                className={state?.mcp.running ? 'status-dot online' : 'status-dot'}
                title={state?.mcp.running ? '网关运行中' : '网关已停止'}
                aria-label={state?.mcp.running ? '网关运行中' : '网关已停止'}
              />
            </div>
            <button
              type="button"
              className={state?.mcp.running ? 'ghost-btn danger' : 'primary-btn'}
              disabled={!state || busy}
              onClick={() => void handleToggleMcpGateway()}
              style={{
                height: 26,
                padding: '0 10px',
                borderRadius: 'var(--radius-control)',
                fontSize: 11.5,
              }}
            >
              {state?.mcp.running ? '停止网关' : '启动网关'}
            </button>
          </div>

          <div
            className="mono"
            style={{
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'space-between',
              fontSize: 11,
              color: 'var(--text-muted)',
              marginTop: -6,
            }}
          >
            <span>{state?.mcp.bindAddr ?? `127.0.0.1:${state?.mcp.localPort ?? 19399}`}</span>
            <span>{state?.mcp.running ? '运行中' : '未启动'}</span>
          </div>

          <div className="hairline" />

          {/* Toolkit Toggles */}
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            <div
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                padding: '10px 12px',
                borderRadius: 'var(--radius-card)',
                background: 'var(--surface-subtle)',
                border: '1px solid var(--border-glass)',
              }}
            >
              <div style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
                <span style={{ fontSize: 12.5, fontWeight: 500, color: 'var(--text-primary)' }}>
                  标准工具包
                </span>
                <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                  mcp:standard · memory / office
                </span>
              </div>
              <ToggleSwitch
                checked={Boolean(state?.mcp.standardToolkit)}
                disabled={!state || busy}
                label="标准工具包"
                onToggle={() => void handleToggleMcpToolkit('standardToolkit')}
              />
            </div>

            <div
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: 8,
                padding: '10px 12px',
                borderRadius: 'var(--radius-card)',
                background: 'var(--surface-subtle)',
                border: '1px solid var(--border-glass)',
              }}
            >
              <div style={{ display: 'flex', flexDirection: 'column', gap: 2, minWidth: 0 }}>
                <span style={{ fontSize: 12.5, fontWeight: 500, color: 'var(--text-primary)' }}>
                  维护工具包
                </span>
                <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                  {state?.mcp.maintAuthConfigured
                    ? `mcp:maint · 指定维护者：${state.mcp.maintOwnerAgentId ?? '已配置'}`
                    : '需先配置本机 maintenance-auth.json'}
                </span>
              </div>
              <ToggleSwitch
                checked={Boolean(state?.mcp.maintToolkit)}
                disabled={!state || busy}
                label="维护工具包"
                onToggle={() => void handleToggleMcpToolkit('maintToolkit')}
              />
            </div>
          </div>

          <div className="hairline" />

          {/* Static Bearer Token Controls (Standard Scope Only) */}
          <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
              <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                <KeyRound size={13.5} style={{ color: 'var(--text-secondary)' }} />
                <span style={{ fontSize: 12.5, fontWeight: 500, color: 'var(--text-primary)' }}>
                  标准 Bearer Token
                </span>
              </div>
              <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                {state?.mcp.hasBearerToken ? 'mcp:standard' : '未签发'}
              </span>
            </div>

            <div
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: 8,
                minHeight: 36,
                padding: '6px 10px',
                borderRadius: 'var(--radius-control)',
                background: 'var(--surface-input)',
                border: '1px solid var(--border-glass)',
              }}
            >
              <span
                className="mono"
                style={{
                  fontSize: 11.5,
                  color: freshToken ? 'var(--text-primary)' : 'var(--text-muted)',
                  overflow: 'hidden',
                  textOverflow: 'ellipsis',
                  whiteSpace: 'nowrap',
                  flex: 1,
                  minWidth: 0,
                  userSelect: freshToken ? 'text' : 'none',
                }}
              >
                {freshToken || state?.mcp.tokenPreview || '—'}
              </span>
              {freshToken && (
                <button
                  type="button"
                  className="icon-btn"
                  title="复制 Token"
                  aria-label="复制 Token"
                  onClick={() => void handleCopyToken('standard')}
                  style={{ width: 24, height: 24, flexShrink: 0 }}
                >
                  {copiedToken ? <Check size={12.5} style={{ color: 'var(--accent-green)' }} /> : <Copy size={12.5} />}
                </button>
              )}
            </div>

            <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
              {!state?.mcp.hasBearerToken ? (
                <button
                  type="button"
                  className="primary-btn"
                  disabled={!state || busy}
                  onClick={() => void handleGenerateToken('standard')}
                  style={{
                    flex: 1,
                    height: 30,
                    borderRadius: 'var(--radius-control)',
                    fontSize: 12,
                  }}
                >
                  生成
                </button>
              ) : (
                <>
                  <button
                    type="button"
                    className="ghost-btn"
                    disabled={busy}
                    onClick={() => void handleRotateToken('standard')}
                    style={{
                      flex: 1,
                      height: 30,
                      borderRadius: 'var(--radius-control)',
                      display: 'inline-flex',
                      alignItems: 'center',
                      justifyContent: 'center',
                      gap: 5,
                      fontSize: 12,
                    }}
                  >
                    <RefreshCw size={12} />
                    轮换
                  </button>
                  <button
                    type="button"
                    className="ghost-btn danger"
                    disabled={busy}
                    onClick={() => void handleRevokeToken('standard')}
                    style={{
                      flex: 1,
                      height: 30,
                      borderRadius: 'var(--radius-control)',
                      display: 'inline-flex',
                      alignItems: 'center',
                      justifyContent: 'center',
                      gap: 5,
                      fontSize: 12,
                    }}
                  >
                    <Trash2 size={12} />
                    吊销
                  </button>
                </>
              )}
            </div>

            {/* Dedicated Maintenance Bearer Token Controls (Strictly Isolated from Standard Token) */}
            {state?.mcp.maintToolkit && (
              <div
                style={{
                  display: 'flex',
                  flexDirection: 'column',
                  gap: 8,
                  paddingTop: 8,
                  borderTop: '1px solid var(--hairline)',
                }}
              >
                <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                  <span style={{ fontSize: 12, fontWeight: 500, color: 'var(--text-primary)' }}>
                    维护专用 Token
                  </span>
                  <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                    {state.mcp.hasMaintBearerToken ? 'mcp:maint' : '未签发'}
                  </span>
                </div>
                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    gap: 8,
                    minHeight: 32,
                    padding: '4px 10px',
                    borderRadius: 'var(--radius-control)',
                    background: 'var(--surface-input)',
                    border: '1px solid var(--border-glass)',
                  }}
                >
                  <span
                    className="mono"
                    style={{
                      fontSize: 11,
                      color: freshMaintToken ? 'var(--text-primary)' : 'var(--text-muted)',
                      overflow: 'hidden',
                      textOverflow: 'ellipsis',
                      whiteSpace: 'nowrap',
                      flex: 1,
                      minWidth: 0,
                      userSelect: freshMaintToken ? 'text' : 'none',
                    }}
                  >
                    {freshMaintToken || state.mcp.maintTokenPreview || '—'}
                  </span>
                  {freshMaintToken && (
                    <button
                      type="button"
                      className="icon-btn"
                      title="复制维护 Token"
                      aria-label="复制维护 Token"
                      onClick={() => void handleCopyToken('maint')}
                      style={{ width: 22, height: 22, flexShrink: 0 }}
                    >
                      {copiedMaintToken ? <Check size={12} style={{ color: 'var(--accent-green)' }} /> : <Copy size={12} />}
                    </button>
                  )}
                </div>
                <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                  {!state.mcp.hasMaintBearerToken ? (
                    <button
                      type="button"
                      className="ghost-btn"
                      disabled={busy || !state.mcp.maintAuthConfigured}
                      title={!state.mcp.maintAuthConfigured ? '需先配置本机 maintenance-auth.json' : undefined}
                      onClick={() => void handleGenerateToken('maint')}
                      style={{
                        flex: 1,
                        height: 28,
                        borderRadius: 'var(--radius-control)',
                        fontSize: 11.5,
                      }}
                    >
                      生成维护令牌
                    </button>
                  ) : (
                    <>
                      <button
                        type="button"
                        className="ghost-btn"
                        disabled={busy || !state.mcp.maintAuthConfigured}
                        onClick={() => void handleRotateToken('maint')}
                        style={{
                          flex: 1,
                          height: 28,
                          borderRadius: 'var(--radius-control)',
                          fontSize: 11.5,
                        }}
                      >
                        轮换
                      </button>
                      <button
                        type="button"
                        className="ghost-btn danger"
                        disabled={busy}
                        onClick={() => void handleRevokeToken('maint')}
                        style={{
                          flex: 1,
                          height: 28,
                          borderRadius: 'var(--radius-control)',
                          fontSize: 11.5,
                        }}
                      >
                        吊销
                      </button>
                    </>
                  )}
                </div>
              </div>
            )}

            {state?.lastError && (
              <div
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: 6,
                  padding: '8px 10px',
                  borderRadius: 'var(--radius-sm)',
                  background: 'var(--accent-red-bg)',
                  border: '1px solid var(--accent-red-border)',
                  fontSize: 12,
                  color: 'var(--text-danger-soft)',
                }}
              >
                <AlertTriangle size={13} style={{ flexShrink: 0 }} />
                <span style={{ overflow: 'hidden', textOverflow: 'ellipsis' }}>{state.lastError}</span>
              </div>
            )}
          </div>

          <div
            style={{
              marginTop: 'auto',
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingTop: 6,
            }}
          >
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 5, fontSize: 11.5, color: 'var(--text-muted)' }}>
              <Lock size={12} />
              Deny-by-default
            </span>
            <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
              OAuth 2.1 + PKCE
            </span>
          </div>
        </div>
      </div>

      {/* Sanitized 200-entry Audit Log Drawer */}
      {auditPresence.present && (
        <div
          className="glass-island-strong uc-menu-pop"
          data-closing={auditPresence.closing || undefined}
          role="region"
          aria-label="审计日志"
          style={{
            position: 'fixed',
            right: 16,
            bottom: 16,
            left: navCollapsed ? 92 : 240,
            height: 252,
            padding: 14,
            borderRadius: 'var(--radius-island)',
            zIndex: 'var(--z-popover)',
            display: 'flex',
            flexDirection: 'column',
            gap: 10,
          }}
        >
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
            <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
              <ScrollText size={14} style={{ color: 'var(--text-secondary)' }} />
              <span style={{ fontSize: 13, fontWeight: 600, color: 'var(--text-primary)' }}>
                审计日志
              </span>
              <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                {auditLogs.length} / {MAX_AUDIT_LOGS}
              </span>
            </div>

            <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <button
                type="button"
                className="ghost-btn"
                disabled={busy || auditLogs.length === 0}
                onClick={() => void handleClearAudit()}
                style={{
                  height: 26,
                  padding: '0 9px',
                  borderRadius: 'var(--radius-control)',
                  fontSize: 11.5,
                }}
              >
                清空
              </button>
              <button
                type="button"
                className="icon-btn"
                title="关闭"
                aria-label="关闭审计日志"
                onClick={() => setAuditOpen(false)}
                style={{ width: 24, height: 24 }}
              >
                <X size={13.5} />
              </button>
            </div>
          </div>

          <div className="hairline" />

          <div style={{ flex: 1, minHeight: 0, overflowY: 'auto' }}>
            {auditLogs.length === 0 ? (
              <div style={{ padding: '36px 8px', textAlign: 'center', fontSize: 12, color: 'var(--text-muted)' }}>
                暂无记录
              </div>
            ) : (
              <table
                className="mono"
                style={{
                  width: '100%',
                  borderCollapse: 'collapse',
                  fontSize: 11.5,
                  textAlign: 'left',
                }}
              >
                <thead>
                  <tr style={{ color: 'var(--text-muted)', borderBottom: '1px solid var(--hairline)' }}>
                    <th style={{ padding: '5px 8px', fontWeight: 500 }}>时间</th>
                    <th style={{ padding: '5px 8px', fontWeight: 500 }}>方法</th>
                    <th style={{ padding: '5px 8px', fontWeight: 500 }}>路径</th>
                    <th style={{ padding: '5px 8px', fontWeight: 500 }}>状态</th>
                    <th style={{ padding: '5px 8px', fontWeight: 500 }}>耗时</th>
                    <th style={{ padding: '5px 8px', fontWeight: 500 }}>鉴权</th>
                  </tr>
                </thead>
                <tbody>
                  {auditLogs.map((entry) => (
                    <tr
                      key={entry.id}
                      style={{
                        borderBottom: '1px solid var(--hairline)',
                        color: 'var(--text-primary)',
                      }}
                    >
                      <td style={{ padding: '6px 8px', color: 'var(--text-muted)', whiteSpace: 'nowrap' }}>
                        {formatAuditTime(entry.time)}
                      </td>
                      <td style={{ padding: '6px 8px', whiteSpace: 'nowrap' }}>
                        {entry.method}
                      </td>
                      <td
                        style={{
                          padding: '6px 8px',
                          maxWidth: 260,
                          overflow: 'hidden',
                          textOverflow: 'ellipsis',
                          whiteSpace: 'nowrap',
                        }}
                      >
                        {entry.path}
                      </td>
                      <td
                        style={{
                          padding: '6px 8px',
                          color:
                            entry.status >= 400
                              ? 'var(--accent-red)'
                              : entry.status >= 300
                                ? 'var(--accent-amber)'
                                : 'var(--accent-green)',
                          whiteSpace: 'nowrap',
                        }}
                      >
                        {entry.status}
                      </td>
                      <td style={{ padding: '6px 8px', color: 'var(--text-secondary)', whiteSpace: 'nowrap' }}>
                        {entry.durationMs}ms
                      </td>
                      <td
                        style={{
                          padding: '6px 8px',
                          color:
                            entry.authResult === 'deny'
                              ? 'var(--accent-red)'
                              : entry.authResult === 'pass'
                                ? 'var(--accent-green)'
                                : 'var(--text-muted)',
                          whiteSpace: 'nowrap',
                        }}
                      >
                        {AUDIT_AUTH_LABEL[entry.authResult]}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
        </div>
      )}

      {/* Route Editor Modal */}
      {editorPresence.present && editorPresence.value && (
        <div
          className="backdrop-in"
          data-closing={editorPresence.closing || undefined}
          onClick={() => setEditorOpen(false)}
          style={{
            position: 'fixed',
            inset: 0,
            background: 'var(--backdrop-scrim)',
            zIndex: 'var(--z-modal)',
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'center',
            padding: 16,
          }}
        >
          <form
            className="glass-island-strong modal-pop"
            data-closing={editorPresence.closing || undefined}
            role="dialog"
            aria-label={editorPresence.value.id ? '编辑路由规则' : '新增路由规则'}
            onClick={(e) => e.stopPropagation()}
            onSubmit={handleSubmitDraft}
            style={{
              width: 'min(420px, 100%)',
              padding: 18,
              borderRadius: 'var(--radius-island)',
              boxShadow: 'var(--modal-shadow)',
              display: 'flex',
              flexDirection: 'column',
              gap: 12,
            }}
          >
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
              <span style={{ fontSize: 13.5, fontWeight: 600, color: 'var(--text-primary)' }}>
                {editorPresence.value.id ? '编辑规则' : '新增规则'}
              </span>
              <button
                type="button"
                className="icon-btn"
                aria-label="关闭"
                onClick={() => setEditorOpen(false)}
                style={{ width: 24, height: 24 }}
              >
                <X size={14} />
              </button>
            </div>

            <div className="hairline" />

            <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 12, color: 'var(--text-secondary)' }}>
              名称
              <input
                type="text"
                value={draft?.name ?? ''}
                onChange={(e) => setDraft((prev) => (prev ? { ...prev, name: e.target.value } : prev))}
                placeholder="例如：本地前端预览"
                style={{
                  height: 32,
                  padding: '0 10px',
                  borderRadius: 'var(--radius-control)',
                  background: 'var(--surface-input)',
                  border: '1px solid var(--border-glass)',
                  color: 'var(--text-primary)',
                  fontSize: 12.5,
                }}
              />
            </label>

            <div style={{ display: 'grid', gridTemplateColumns: '110px minmax(0, 1fr)', gap: 8 }}>
              <div style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 12, color: 'var(--text-secondary)' }}>
                <span>端口</span>
                <UcGlassSelect<TunnelPublicPort>
                  ariaLabel="公网端口"
                  mono
                  minWidth={110}
                  value={draft?.publicPort ?? 443}
                  options={ALLOWED_FUNNEL_PORTS.map((p) => ({ value: p, label: String(p) }))}
                  onChange={(nextPort) =>
                    setDraft((prev) => (prev ? { ...prev, publicPort: nextPort } : prev))
                  }
                />
              </div>

              <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 12, color: 'var(--text-secondary)' }}>
                路径前缀
                <input
                  type="text"
                  className="mono"
                  value={draft?.pathPrefix ?? ''}
                  onChange={(e) => setDraft((prev) => (prev ? { ...prev, pathPrefix: e.target.value } : prev))}
                  placeholder="/mcp"
                  style={{
                    height: 32,
                    padding: '0 10px',
                    borderRadius: 'var(--radius-control)',
                    background: 'var(--surface-input)',
                    border: '1px solid var(--border-glass)',
                    color: 'var(--text-primary)',
                    fontSize: 12,
                  }}
                />
              </label>
            </div>

            <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 12, color: 'var(--text-secondary)' }}>
              目标地址
              <input
                type="text"
                className="mono"
                value={draft?.targetUrl ?? ''}
                onChange={(e) => setDraft((prev) => (prev ? { ...prev, targetUrl: e.target.value } : prev))}
                placeholder="http://127.0.0.1:3000"
                style={{
                  height: 32,
                  padding: '0 10px',
                  borderRadius: 'var(--radius-control)',
                  background: 'var(--surface-input)',
                  border: '1px solid var(--border-glass)',
                  color: 'var(--text-primary)',
                  fontSize: 12,
                }}
              />
            </label>

            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
              <div
                style={{
                  display: 'inline-flex',
                  alignItems: 'center',
                  gap: 8,
                  fontSize: 12.5,
                  color: 'var(--text-primary)',
                  userSelect: 'none',
                }}
              >
                <ToggleSwitch
                  checked={Boolean(draft?.stripPrefix)}
                  label="剥离路径前缀"
                  onToggle={() =>
                    setDraft((prev) => (prev ? { ...prev, stripPrefix: !prev.stripPrefix } : prev))
                  }
                />
                <span
                  style={{ cursor: 'pointer' }}
                  onClick={() =>
                    setDraft((prev) => (prev ? { ...prev, stripPrefix: !prev.stripPrefix } : prev))
                  }
                >
                  剥离路径前缀
                </span>
              </div>

              <UcGlassSelect<TunnelAuthMode>
                ariaLabel="鉴权方式"
                minWidth={122}
                value={draft?.authMode ?? 'bearer'}
                options={[
                  { value: 'oauth2', label: 'OAuth 2.1' },
                  { value: 'bearer', label: 'Bearer' },
                  ...(!draft?.isPresetMcp ? [{ value: 'none' as const, label: '无鉴权' }] : []),
                ]}
                onChange={(nextAuth) =>
                  setDraft((prev) => (prev ? { ...prev, authMode: nextAuth } : prev))
                }
              />
            </div>

            {draftError && (
              <div
                style={{
                  fontSize: 12,
                  color: 'var(--text-danger-soft)',
                  background: 'var(--accent-red-bg)',
                  border: '1px solid var(--accent-red-border)',
                  borderRadius: 'var(--radius-sm)',
                  padding: '6px 10px',
                }}
              >
                {draftError}
              </div>
            )}

            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8, marginTop: 4 }}>
              <button
                type="button"
                className="ghost-btn"
                onClick={() => setEditorOpen(false)}
                style={{
                  height: 30,
                  padding: '0 12px',
                  borderRadius: 'var(--radius-control)',
                  fontSize: 12,
                }}
              >
                取消
              </button>
              <button
                type="submit"
                className="primary-btn"
                disabled={busy}
                style={{
                  height: 30,
                  padding: '0 14px',
                  borderRadius: 'var(--radius-control)',
                  fontSize: 12,
                }}
              >
                保存
              </button>
            </div>
          </form>
        </div>
      )}

      {/* Explicit Confirmation Modal for authMode === 'none' */}
      {confirmNonePresence.present && confirmNonePresence.value && (
        <div
          className="backdrop-in"
          data-closing={confirmNonePresence.closing || undefined}
          onClick={() => setConfirmNoneRule(null)}
          style={{
            position: 'fixed',
            inset: 0,
            background: 'var(--backdrop-scrim-soft)',
            zIndex: 'var(--z-modal-nested)',
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'center',
            padding: 16,
          }}
        >
          <div
            className="glass-island-strong modal-pop"
            data-closing={confirmNonePresence.closing || undefined}
            role="alertdialog"
            aria-label="确认无鉴权暴露"
            onClick={(e) => e.stopPropagation()}
            style={{
              width: 'min(360px, 100%)',
              padding: 18,
              borderRadius: 'var(--radius-island)',
              boxShadow: 'var(--modal-shadow)',
              display: 'flex',
              flexDirection: 'column',
              gap: 12,
            }}
          >
            <div style={{ display: 'flex', alignItems: 'center', gap: 8, color: 'var(--accent-amber)' }}>
              <ShieldAlert size={16} />
              <span style={{ fontSize: 13.5, fontWeight: 600, color: 'var(--text-primary)' }}>
                确认使用无鉴权模式
              </span>
            </div>
            <div style={{ fontSize: 12.5, color: 'var(--text-secondary)', lineHeight: 1.5 }}>
              公网访问 <span className="mono">{normalizePathPrefix(confirmNonePresence.value.pathPrefix)}</span> 将直接转发至{' '}
              <span className="mono">{confirmNonePresence.value.targetUrl}</span>，不经过任何门禁校验。
            </div>
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
              <button
                type="button"
                className="ghost-btn"
                onClick={() => setConfirmNoneRule(null)}
                style={{
                  height: 30,
                  padding: '0 12px',
                  borderRadius: 'var(--radius-control)',
                  fontSize: 12,
                }}
              >
                返回
              </button>
              <button
                type="button"
                className="ghost-btn danger"
                disabled={busy}
                onClick={() => void commitRouteDraft(confirmNonePresence.value!)}
                style={{
                  height: 30,
                  padding: '0 12px',
                  borderRadius: 'var(--radius-control)',
                  fontSize: 12,
                }}
              >
                确认暴露
              </button>
            </div>
          </div>
        </div>
      )}
    </section>
  );
}
