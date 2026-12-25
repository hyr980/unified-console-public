// Phase 2/3 Tunnel & Remote MCP Gateway typed IPC wrapper with safe browser-mode fallback.
import type { ServiceStatusItem } from './types';

export type TunnelPublicPort = 443 | 8443 | 10000;
export type TunnelAuthMode = 'oauth2' | 'bearer' | 'none';
export type TunnelLoginState = 'logged_out' | 'needs_login' | 'running' | 'stopped' | 'error';

export const ALLOWED_FUNNEL_PORTS: readonly TunnelPublicPort[] = [443, 8443, 10000];
export const MAX_AUDIT_LOGS = 200;

/** Core UC native service ports that must never be proxied directly through the tunnel. */
export const BLOCKED_CORE_PORTS: readonly number[] = [19395, 8787, 19391];

export interface TunnelRouteRule {
  id: string;
  name: string;
  enabled: boolean;
  publicPort: TunnelPublicPort;
  pathPrefix: string;
  targetUrl: string;
  stripPrefix: boolean;
  authMode: TunnelAuthMode;
  isPresetMcp?: boolean;
}

export interface TunnelMcpConfig {
  running: boolean;
  bindAddr: string | null;
  standardToolkit: boolean;
  maintToolkit: boolean;
  maintAuthConfigured: boolean;
  maintOwnerAgentId: string | null;
  hasBearerToken: boolean;
  tokenPreview: string | null;
  tokenCreatedAt: string | null;
  hasMaintBearerToken: boolean;
  maintTokenPreview: string | null;
  localPort: number;
}

export interface TunnelAuditEntry {
  id: string;
  time: string;
  method: string;
  path: string;
  status: number;
  durationMs: number;
  authResult: 'pass' | 'deny' | 'none';
}

export interface TunnelStateDto {
  enabled: boolean;
  loginState: TunnelLoginState;
  hostname: string;
  fqdn: string | null;
  authUrl: string | null;
  publicPort: TunnelPublicPort;
  routes: TunnelRouteRule[];
  mcp: TunnelMcpConfig;
  auditLogs: TunnelAuditEntry[];
  lastError: string | null;
  previewMode?: boolean;
}

// ── Raw DTOs matching desktop/src-tauri/src/tunnel.rs ────────────────────────

interface RawTunnelStatusEnvelope {
  available?: boolean;
  binaryPath?: string;
  daemonRunning?: boolean;
  stateDir?: string;
  blockedPorts?: number[];
  status?: Record<string, unknown> | null;
}

interface RawRemoteGatewayConfigDto {
  enabled: boolean;
  bindHost: string;
  port: number;
  publicBaseUrl: string | null;
  enableStandardToolkit: boolean;
  enableMaintToolkit: boolean;
  standardAgentId?: string | null;
  maintAgentId?: string | null;
  allowedClientIds: string[];
  allowedMaintClientIds?: string[];
}

interface RawRemoteMcpStatusDto {
  available: boolean;
  binaryPath: string;
  running: boolean;
  bindAddr: string | null;
  startedAtMs: number | null;
  maintAuthConfigured?: boolean;
  maintOwnerAgentId?: string | null;
  config: RawRemoteGatewayConfigDto;
}

interface RawBearerTokenSummaryDto {
  id: string;
  label: string;
  scopes?: string[];
  createdAtMs: number;
  revoked: boolean;
  revokedAtMs: number | null;
}

interface RawCreatedBearerTokenDto {
  id: string;
  label: string;
  scopes?: string[];
  token: string;
  createdAtMs: number;
}

interface TauriInvoke {
  <T = unknown>(cmd: string, args?: Record<string, unknown>): Promise<T>;
}

const PREVIEW_STORAGE_KEY = 'uc.tunnel.preview.v1';
const PORT_PREF_STORAGE_KEY = 'uc.tunnel.port.v1';

// In-memory cache of the latest active token ids for rotate/revoke in desktop mode.
let lastActiveTokenId: string | null = null;
let lastTokenPreview: string | null = null;
let lastActiveMaintTokenId: string | null = null;
let lastMaintTokenPreview: string | null = null;

export function isTauriDesktop(): boolean {
  if (typeof window === 'undefined') return false;
  return Boolean((window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function getTunnelInvoke(): TauriInvoke | null {
  if (!isTauriDesktop()) return null;
  const w = window as unknown as {
    __TAURI_INTERNALS__?: { invoke?: TauriInvoke };
    __TAURI__?: { core?: { invoke?: TauriInvoke } };
  };
  return w.__TAURI_INTERNALS__?.invoke ?? w.__TAURI__?.core?.invoke ?? null;
}

function requireInvoke(): TauriInvoke {
  const invoke = getTunnelInvoke();
  if (!invoke) {
    throw new Error('Tauri IPC unavailable');
  }
  return invoke;
}

function readStoredPublicPort(): TunnelPublicPort {
  try {
    const raw = Number(window.localStorage.getItem(PORT_PREF_STORAGE_KEY));
    if (ALLOWED_FUNNEL_PORTS.includes(raw as TunnelPublicPort)) {
      return raw as TunnelPublicPort;
    }
  } catch {
    // ignore storage errors
  }
  return 443;
}

function writeStoredPublicPort(port: TunnelPublicPort): void {
  try {
    window.localStorage.setItem(PORT_PREF_STORAGE_KEY, String(port));
  } catch {
    // ignore storage errors
  }
}

function normalizePublicPort(raw: unknown, fallback: TunnelPublicPort = 443): TunnelPublicPort {
  const n = Number(raw);
  if (ALLOWED_FUNNEL_PORTS.includes(n as TunnelPublicPort)) {
    return n as TunnelPublicPort;
  }
  return fallback;
}

export function normalizePathPrefix(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return '/';
  const withSlash = trimmed.startsWith('/') ? trimmed : `/${trimmed}`;
  const collapsed = withSlash.replace(/\/{2,}/g, '/');
  if (collapsed.length > 1 && collapsed.endsWith('/')) {
    return collapsed.slice(0, -1);
  }
  return collapsed;
}

export function parseTargetUrl(raw: string): URL | null {
  try {
    const u = new URL(raw.trim());
    if (u.protocol !== 'http:' && u.protocol !== 'https:') return null;
    return u;
  } catch {
    return null;
  }
}

export function isValidLoopbackTarget(raw: string): boolean {
  const u = parseTargetUrl(raw);
  if (!u) return false;
  const host = u.hostname.toLowerCase();
  if (host !== '127.0.0.1' && host !== 'localhost') return false;
  const port = Number(u.port || (u.protocol === 'https:' ? 443 : 80));
  return Number.isInteger(port) && port >= 1 && port <= 65535;
}

export function isBlockedCorePort(raw: string): boolean {
  const u = parseTargetUrl(raw);
  if (!u) return false;
  const port = Number(u.port || (u.protocol === 'https:' ? 443 : 80));
  return BLOCKED_CORE_PORTS.includes(port);
}

export function validateRouteDraft(
  route: Pick<TunnelRouteRule, 'name' | 'pathPrefix' | 'targetUrl' | 'authMode' | 'isPresetMcp'>,
): string | null {
  if (!route.name.trim()) return '请输入规则名称';
  const prefix = normalizePathPrefix(route.pathPrefix);
  if (!prefix.startsWith('/')) return '路径前缀需以 / 开头';
  if (!isValidLoopbackTarget(route.targetUrl)) {
    return '仅允许 127.0.0.1 或 localhost 回环地址';
  }
  if (isBlockedCorePort(route.targetUrl)) {
    return '禁止直连核心端口 (19395 / 8787 / 19391)';
  }
  if (route.isPresetMcp && route.authMode === 'none') {
    return '预设 MCP 路由禁止无鉴权';
  }
  return null;
}

function makePreviewToken(): string {
  const chars = 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789';
  let suffix = '';
  for (let i = 0; i < 24; i += 1) {
    suffix += chars[Math.floor(Math.random() * chars.length)];
  }
  return `uc_preview_${suffix}`;
}

function maskToken(token: string): string {
  if (token.length <= 8) return 'uc_••••';
  return `${token.slice(0, 3)}••••••••${token.slice(-4)}`;
}

function createInitialPreviewState(): TunnelStateDto {
  const now = Date.now();
  return {
    enabled: false,
    loginState: 'needs_login',
    hostname: 'uc-tunnel',
    fqdn: 'uc-tunnel.tail-xxxx.ts.net',
    authUrl: 'https://login.tailscale.com/a/example-auth',
    publicPort: 443,
    routes: [
      {
        id: 'route-mcp-preset',
        name: 'UC 远程 MCP',
        enabled: false,
        publicPort: 443,
        pathPrefix: '/mcp',
        targetUrl: 'http://127.0.0.1:19399',
        stripPrefix: false,
        authMode: 'oauth2',
        isPresetMcp: true,
      },
    ],
    mcp: {
      running: false,
      bindAddr: null,
      standardToolkit: true,
      maintToolkit: false,
      maintAuthConfigured: false,
      maintOwnerAgentId: null,
      hasBearerToken: false,
      tokenPreview: null,
      tokenCreatedAt: null,
      hasMaintBearerToken: false,
      maintTokenPreview: null,
      localPort: 19399,
    },
    auditLogs: [
      {
        id: 'aud-1',
        time: new Date(now - 90_000).toISOString(),
        method: 'POST',
        path: '/mcp',
        status: 200,
        durationMs: 42,
        authResult: 'pass',
      },
      {
        id: 'aud-2',
        time: new Date(now - 45_000).toISOString(),
        method: 'GET',
        path: '/unknown',
        status: 404,
        durationMs: 3,
        authResult: 'none',
      },
      {
        id: 'aud-3',
        time: new Date(now - 12_000).toISOString(),
        method: 'POST',
        path: '/mcp',
        status: 401,
        durationMs: 2,
        authResult: 'deny',
      },
    ],
    lastError: null,
    previewMode: true,
  };
}

let previewStateCache: TunnelStateDto | null = null;

function readPreviewState(): TunnelStateDto {
  if (previewStateCache) return previewStateCache;
  try {
    const raw = window.localStorage.getItem(PREVIEW_STORAGE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw) as Partial<TunnelStateDto>;
      const base = createInitialPreviewState();
      previewStateCache = {
        ...base,
        ...parsed,
        publicPort: ALLOWED_FUNNEL_PORTS.includes(parsed.publicPort as TunnelPublicPort)
          ? (parsed.publicPort as TunnelPublicPort)
          : 443,
        routes: Array.isArray(parsed.routes) ? parsed.routes : base.routes,
        mcp: { ...base.mcp, ...(parsed.mcp ?? {}) },
        auditLogs: Array.isArray(parsed.auditLogs)
          ? parsed.auditLogs.slice(0, MAX_AUDIT_LOGS)
          : base.auditLogs,
        previewMode: true,
      };
      return previewStateCache;
    }
  } catch {
    // ignore storage errors
  }
  previewStateCache = createInitialPreviewState();
  return previewStateCache;
}

function writePreviewState(next: TunnelStateDto): TunnelStateDto {
  const sanitized: TunnelStateDto = {
    ...next,
    auditLogs: next.auditLogs.slice(0, MAX_AUDIT_LOGS),
    previewMode: true,
  };
  previewStateCache = sanitized;
  try {
    window.localStorage.setItem(PREVIEW_STORAGE_KEY, JSON.stringify(sanitized));
  } catch {
    // ignore storage quota errors
  }
  return sanitized;
}

// ── Normalizers for real backend payloads ────────────────────────────────────

function mapLoginState(
  daemonRunning: boolean,
  statusObj: Record<string, unknown> | null | undefined,
): {
  enabled: boolean;
  loginState: TunnelLoginState;
  fqdn: string | null;
  hostname: string;
  authUrl: string | null;
  lastError: string | null;
} {
  const s = statusObj ?? {};
  const rawRunning = Boolean(s.running ?? s.funnelRunning ?? s.enabled ?? false);
  const rawState = String(s.loginState ?? s.backendState ?? s.state ?? '').toLowerCase();
  const rawError = typeof s.error === 'string' && s.error.trim()
    ? s.error.trim()
    : typeof s.lastError === 'string' && s.lastError.trim()
      ? s.lastError.trim()
      : null;
  const authUrl = typeof s.authUrl === 'string' && s.authUrl.trim()
    ? s.authUrl.trim()
    : typeof s.authURL === 'string' && s.authURL.trim()
      ? s.authURL.trim()
      : null;
  const fqdn = typeof s.fqdn === 'string' && s.fqdn.trim()
    ? s.fqdn.trim()
    : typeof s.dnsName === 'string' && s.dnsName.trim()
      ? s.dnsName.trim().replace(/\.$/, '')
      : typeof s.domain === 'string' && s.domain.trim()
        ? s.domain.trim()
        : null;
  const hostname = typeof s.hostname === 'string' && s.hostname.trim()
    ? s.hostname.trim()
    : fqdn
      ? fqdn.split('.')[0]
      : 'uc-tunnel';

  let loginState: TunnelLoginState = 'stopped';
  if (rawError) {
    loginState = 'error';
  } else if (!daemonRunning) {
    loginState = 'stopped';
  } else if (rawState.includes('needslogin') || rawState.includes('needs_login') || (authUrl && !rawRunning)) {
    loginState = 'needs_login';
  } else if (rawState.includes('logout') || rawState.includes('logged_out')) {
    loginState = 'logged_out';
  } else if (rawRunning || rawState === 'running') {
    loginState = 'running';
  } else {
    loginState = 'stopped';
  }

  return {
    enabled: daemonRunning && rawRunning,
    loginState,
    fqdn,
    hostname,
    authUrl,
    lastError: rawError,
  };
}

function mapRoutes(raw: unknown, defaultPort: TunnelPublicPort): TunnelRouteRule[] {
  const list = Array.isArray(raw)
    ? raw
    : raw && typeof raw === 'object' && Array.isArray((raw as { routes?: unknown }).routes)
      ? (raw as { routes: unknown[] }).routes
      : [];
  return list
    .filter((item): item is Record<string, unknown> => Boolean(item) && typeof item === 'object')
    .map((item, idx) => {
      const authRaw = String(item.authMode ?? 'bearer').toLowerCase();
      const authMode: TunnelAuthMode = authRaw === 'oauth2' || authRaw === 'none' ? authRaw : 'bearer';
      const pathPrefix = normalizePathPrefix(String(item.pathPrefix ?? '/'));
      const isPresetMcp = Boolean(item.isMcpPreset ?? item.isPresetMcp) || pathPrefix === '/mcp';
      return {
        id: typeof item.id === 'string' && item.id.trim() ? item.id.trim() : `route-${idx}`,
        name: typeof item.name === 'string' && item.name.trim() ? item.name.trim() : pathPrefix,
        enabled: Boolean(item.enabled),
        publicPort: normalizePublicPort(item.publicPort, defaultPort),
        pathPrefix,
        targetUrl: typeof item.targetUrl === 'string' ? item.targetUrl.trim() : 'http://127.0.0.1:19399',
        stripPrefix: Boolean(item.stripPrefix),
        authMode: isPresetMcp && authMode === 'none' ? 'oauth2' : authMode,
        isPresetMcp: isPresetMcp || undefined,
      };
    });
}

function mapAuditLogs(raw: unknown): TunnelAuditEntry[] {
  const list = Array.isArray(raw)
    ? raw
    : raw && typeof raw === 'object' && Array.isArray((raw as { entries?: unknown }).entries)
      ? (raw as { entries: unknown[] }).entries
      : [];
  return list
    .filter((item): item is Record<string, unknown> => Boolean(item) && typeof item === 'object')
    .slice(0, MAX_AUDIT_LOGS)
    .map((item, idx) => {
      const rawTime = item.time ?? item.ts ?? item.timestamp ?? new Date().toISOString();
      const time = typeof rawTime === 'number'
        ? new Date(rawTime).toISOString()
        : String(rawTime);
      const rawAuth = String(item.authResult ?? item.auth ?? item.authStatus ?? 'none').toLowerCase();
      const authResult: 'pass' | 'deny' | 'none' =
        rawAuth === 'pass' || rawAuth === 'passed' || rawAuth === 'ok' || rawAuth === 'allow' || rawAuth === 'allowed'
          ? 'pass'
          : rawAuth === 'deny' || rawAuth === 'denied' || rawAuth === 'reject' || rawAuth === 'rejected'
            ? 'deny'
            : 'none';
      const durationMs = Number(item.durationMs ?? item.duration_ms ?? item.latencyMs ?? 0);
      return {
        id: typeof item.id === 'string' && item.id.trim() ? item.id.trim() : `aud-${idx}-${time}`,
        time,
        method: String(item.method ?? 'GET').toUpperCase(),
        path: String(item.path ?? '/'),
        status: Number(item.status ?? item.statusCode ?? 0),
        durationMs: Number.isFinite(durationMs) ? Math.max(0, Math.round(durationMs)) : 0,
        authResult,
      };
    });
}

function isMaintToken(t: RawBearerTokenSummaryDto): boolean {
  return Array.isArray(t.scopes) && t.scopes.includes('mcp:maint');
}

function pickActiveToken(
  tokens: RawBearerTokenSummaryDto[],
  kind: 'standard' | 'maint' = 'standard',
): RawBearerTokenSummaryDto | null {
  const active = tokens.filter((t) => {
    if (t.revoked) return false;
    return kind === 'maint' ? isMaintToken(t) : !isMaintToken(t);
  });
  if (active.length === 0) return null;
  active.sort((a, b) => b.createdAtMs - a.createdAtMs);
  return active[0];
}

async function fetchLiveTunnelState(): Promise<TunnelStateDto> {
  const invoke = requireInvoke();
  const [statusEnv, routesRes, logsRes, mcpStatus, tokens] = await Promise.all([
    invoke<RawTunnelStatusEnvelope>('tunnel_status'),
    invoke<{ routes?: unknown[] }>('tunnel_routes_get'),
    invoke<{ entries?: unknown[] }>('tunnel_logs_list', { limit: MAX_AUDIT_LOGS }),
    invoke<RawRemoteMcpStatusDto>('remote_mcp_status'),
    invoke<RawBearerTokenSummaryDto[]>('remote_mcp_tokens_list'),
  ]);

  const storedPort = readStoredPublicPort();
  const mappedStatus = mapLoginState(Boolean(statusEnv?.daemonRunning), statusEnv?.status);
  const routes = mapRoutes(routesRes, storedPort);
  const publicPort = routes[0]?.publicPort ?? storedPort;
  const auditLogs = mapAuditLogs(logsRes);

  const tokenList = Array.isArray(tokens) ? tokens : [];
  const activeToken = pickActiveToken(tokenList, 'standard');
  if (activeToken) {
    if (lastActiveTokenId !== activeToken.id) {
      lastActiveTokenId = activeToken.id;
      lastTokenPreview = `${activeToken.label} (${activeToken.id})`;
    }
  } else {
    lastActiveTokenId = null;
    lastTokenPreview = null;
  }

  const activeMaintToken = pickActiveToken(tokenList, 'maint');
  if (activeMaintToken) {
    if (lastActiveMaintTokenId !== activeMaintToken.id) {
      lastActiveMaintTokenId = activeMaintToken.id;
      lastMaintTokenPreview = `${activeMaintToken.label} (${activeMaintToken.id})`;
    }
  } else {
    lastActiveMaintTokenId = null;
    lastMaintTokenPreview = null;
  }

  return {
    enabled: mappedStatus.enabled,
    loginState: mappedStatus.loginState,
    hostname: mappedStatus.hostname,
    fqdn: mappedStatus.fqdn,
    authUrl: mappedStatus.authUrl,
    publicPort,
    routes,
    mcp: {
      running: Boolean(mcpStatus.running),
      bindAddr: mcpStatus.bindAddr ?? null,
      standardToolkit: mcpStatus.config.enableStandardToolkit,
      maintToolkit: mcpStatus.config.enableMaintToolkit,
      maintAuthConfigured: Boolean(mcpStatus.maintAuthConfigured),
      maintOwnerAgentId: mcpStatus.maintOwnerAgentId ?? null,
      hasBearerToken: Boolean(activeToken),
      tokenPreview: activeToken ? (lastTokenPreview ?? `${activeToken.label} (${activeToken.id})`) : null,
      tokenCreatedAt: activeToken ? new Date(activeToken.createdAtMs).toISOString() : null,
      hasMaintBearerToken: Boolean(activeMaintToken),
      maintTokenPreview: activeMaintToken
        ? (lastMaintTokenPreview ?? `${activeMaintToken.label} (${activeMaintToken.id})`)
        : null,
      localPort: mcpStatus.config.port,
    },
    auditLogs,
    lastError: mappedStatus.lastError,
    previewMode: false,
  };
}

// ── Public API (strictly uses real Tauri commands when in desktop mode) ─────

/**
 * Pure read-only probe of the `uc-tsnet` public tunnel status for the sidebar service menu.
 * Never spawns `uc-tsnet` and never equates a running helper process with public Funnel exposure.
 */
export async function probeTunnelServiceStatus(): Promise<ServiceStatusItem> {
  const base: ServiceStatusItem = {
    id: 'tunnel',
    label: '公网隧道',
    phase: 'stopped',
    port: 443,
    portText: 'tsnet',
    statusLabel: '已停止',
    isExtension: true,
  };

  if (!isTauriDesktop()) {
    const cur = readPreviewState();
    const enabledPorts = Array.from(
      new Set(cur.routes.filter((r) => r.enabled).map((r) => r.publicPort)),
    ).sort((a, b) => a - b);
    if (cur.lastError) {
      return { ...base, phase: 'error', statusLabel: '异常' };
    }
    if (!cur.enabled) {
      return base;
    }
    if (cur.loginState === 'running' && enabledPorts.length > 0) {
      return {
        ...base,
        phase: 'ready',
        port: enabledPorts[0],
        portText: enabledPorts.map((p) => `:${p}`).join(','),
        statusLabel: '公网已开放',
      };
    }
    return {
      ...base,
      phase: 'starting',
      statusLabel: cur.loginState === 'running' ? '无启用路由' : '待登录',
    };
  }

  try {
    const invoke = requireInvoke();
    const env = await invoke<RawTunnelStatusEnvelope>('tunnel_status');
    const daemonRunning = Boolean(env?.daemonRunning);
    const s = (env?.status ?? null) as Record<string, unknown> | null;
    if (!daemonRunning || !s) {
      return base;
    }

    const mapped = mapLoginState(daemonRunning, s);
    const activePorts = Array.isArray(s.activePorts)
      ? (s.activePorts as unknown[])
          .map((p) => Number(p))
          .filter((p) => Number.isInteger(p) && p > 0)
          .sort((a, b) => a - b)
      : [];
    const loggedIn = Boolean(s.loggedIn);

    if (mapped.lastError) {
      return {
        ...base,
        phase: 'error',
        statusLabel: '异常',
      };
    }
    if (!mapped.enabled) {
      return base;
    }
    if (loggedIn && activePorts.length > 0) {
      return {
        ...base,
        phase: 'ready',
        port: activePorts[0],
        portText: activePorts.map((p) => `:${p}`).join(','),
        statusLabel: '公网已开放',
      };
    }
    return {
      ...base,
      phase: 'starting',
      statusLabel: !loggedIn
        ? mapped.loginState === 'needs_login'
          ? '待登录'
          : '连接中'
        : '无启用路由',
    };
  } catch {
    return {
      ...base,
      phase: 'error',
      statusLabel: '探活失败',
    };
  }
}

export async function getTunnelState(): Promise<TunnelStateDto> {
  if (!isTauriDesktop()) return { ...readPreviewState() };
  return fetchLiveTunnelState();
}

export async function setTunnelEnabled(enabled: boolean): Promise<TunnelStateDto> {
  if (!isTauriDesktop()) {
    const cur = readPreviewState();
    return writePreviewState({
      ...cur,
      enabled,
      loginState: enabled
        ? cur.loginState === 'needs_login' || cur.loginState === 'logged_out'
          ? 'running'
          : cur.loginState
        : 'stopped',
      lastError: null,
    });
  }
  const invoke = requireInvoke();
  if (enabled) {
    await invoke('tunnel_start', { hostname: null });
  } else {
    await invoke('tunnel_stop');
  }
  return fetchLiveTunnelState();
}

export async function emergencyStopTunnel(): Promise<TunnelStateDto> {
  if (!isTauriDesktop()) {
    const cur = readPreviewState();
    return writePreviewState({
      ...cur,
      enabled: false,
      loginState: 'stopped',
      routes: cur.routes.map((r) => ({ ...r, enabled: false })),
      auditLogs: [
        {
          id: `aud-stop-${Date.now()}`,
          time: new Date().toISOString(),
          method: 'SYS',
          path: '/_emergency_stop',
          status: 200,
          durationMs: 0,
          authResult: 'pass' as const,
        },
        ...cur.auditLogs,
      ].slice(0, MAX_AUDIT_LOGS),
    });
  }
  const invoke = requireInvoke();
  await invoke('tunnel_emergency_stop');
  return fetchLiveTunnelState();
}

function toDaemonRoutes(routes: TunnelRouteRule[]) {
  return routes.map((r) => ({
    id: r.id,
    name: r.name,
    enabled: Boolean(r.enabled),
    publicPort: r.publicPort,
    pathPrefix: normalizePathPrefix(r.pathPrefix),
    targetUrl: r.targetUrl.trim(),
    stripPrefix: Boolean(r.stripPrefix),
    authMode: r.authMode,
    isMcpPreset: Boolean(r.isPresetMcp),
    ...(r.authMode === 'none' && !r.isPresetMcp ? { allowUnauthenticated: true } : {}),
  }));
}

export async function setTunnelPublicPort(port: TunnelPublicPort): Promise<TunnelStateDto> {
  writeStoredPublicPort(port);
  if (!isTauriDesktop()) {
    const cur = readPreviewState();
    return writePreviewState({
      ...cur,
      publicPort: port,
      routes: cur.routes.map((r) => ({ ...r, publicPort: port })),
    });
  }
  const invoke = requireInvoke();
  const routesRes = await invoke<{ routes?: unknown[] }>('tunnel_routes_get');
  const existing = mapRoutes(routesRes, port);
  if (existing.length > 0) {
    const updated = existing.map((r) => ({ ...r, publicPort: port }));
    await invoke('tunnel_routes_set', { routes: toDaemonRoutes(updated) });
  }
  return fetchLiveTunnelState();
}

export async function startTunnelLogin(): Promise<TunnelStateDto> {
  if (!isTauriDesktop()) {
    const cur = readPreviewState();
    return writePreviewState({
      ...cur,
      loginState: 'needs_login',
      authUrl: cur.authUrl || 'https://login.tailscale.com/a/example-auth',
    });
  }
  const invoke = requireInvoke();
  await invoke('tunnel_start', { hostname: null });
  return fetchLiveTunnelState();
}

export async function saveTunnelRoutes(routes: TunnelRouteRule[]): Promise<TunnelStateDto> {
  if (!isTauriDesktop()) {
    const cur = readPreviewState();
    return writePreviewState({ ...cur, routes });
  }
  const invoke = requireInvoke();
  await invoke('tunnel_routes_set', { routes: toDaemonRoutes(routes) });
  return fetchLiveTunnelState();
}

export async function updateTunnelMcpConfig(
  patch: Partial<Pick<TunnelMcpConfig, 'standardToolkit' | 'maintToolkit'>>,
): Promise<TunnelStateDto> {
  if (!isTauriDesktop()) {
    const cur = readPreviewState();
    return writePreviewState({
      ...cur,
      mcp: { ...cur.mcp, ...patch },
    });
  }
  const invoke = requireInvoke();
  const current = await invoke<RawRemoteGatewayConfigDto>('remote_mcp_config_get');
  const nextConfig: RawRemoteGatewayConfigDto = {
    ...current,
    enableStandardToolkit:
      patch.standardToolkit !== undefined ? patch.standardToolkit : current.enableStandardToolkit,
    enableMaintToolkit:
      patch.maintToolkit !== undefined ? patch.maintToolkit : current.enableMaintToolkit,
  };
  await invoke('remote_mcp_config_set', { config: nextConfig });
  return fetchLiveTunnelState();
}

export async function startRemoteMcpGateway(): Promise<TunnelStateDto> {
  if (!isTauriDesktop()) {
    const cur = readPreviewState();
    return writePreviewState({
      ...cur,
      mcp: {
        ...cur.mcp,
        running: true,
        bindAddr: `127.0.0.1:${cur.mcp.localPort}`,
      },
    });
  }
  const invoke = requireInvoke();
  await invoke<RawRemoteMcpStatusDto>('remote_mcp_start');
  return fetchLiveTunnelState();
}

export async function stopRemoteMcpGateway(): Promise<TunnelStateDto> {
  if (!isTauriDesktop()) {
    const cur = readPreviewState();
    return writePreviewState({
      ...cur,
      mcp: {
        ...cur.mcp,
        running: false,
        bindAddr: null,
      },
    });
  }
  const invoke = requireInvoke();
  await invoke<RawRemoteMcpStatusDto>('remote_mcp_stop');
  return fetchLiveTunnelState();
}

export async function generateTunnelBearerToken(
  kind: 'standard' | 'maint' = 'standard',
): Promise<{ state: TunnelStateDto; token: string }> {
  if (!isTauriDesktop()) {
    const token = makePreviewToken();
    const cur = readPreviewState();
    const state = writePreviewState({
      ...cur,
      mcp: kind === 'maint'
        ? {
            ...cur.mcp,
            hasMaintBearerToken: true,
            maintTokenPreview: maskToken(token),
          }
        : {
            ...cur.mcp,
            hasBearerToken: true,
            tokenPreview: maskToken(token),
            tokenCreatedAt: new Date().toISOString(),
          },
    });
    return { state, token };
  }
  const invoke = requireInvoke();
  const created = await invoke<RawCreatedBearerTokenDto>('remote_mcp_token_create', {
    label: kind === 'maint' ? '维护专用令牌' : '标准令牌',
    scope: kind === 'maint' ? 'mcp:maint' : 'mcp:standard',
  });
  if (kind === 'maint') {
    lastActiveMaintTokenId = created.id;
    lastMaintTokenPreview = maskToken(created.token);
  } else {
    lastActiveTokenId = created.id;
    lastTokenPreview = maskToken(created.token);
  }
  const state = await fetchLiveTunnelState();
  return { state, token: created.token };
}

export async function rotateTunnelBearerToken(
  kind: 'standard' | 'maint' = 'standard',
): Promise<{ state: TunnelStateDto; token: string }> {
  if (!isTauriDesktop()) {
    return generateTunnelBearerToken(kind);
  }
  const invoke = requireInvoke();
  let targetId = kind === 'maint' ? lastActiveMaintTokenId : lastActiveTokenId;
  if (!targetId) {
    const tokens = await invoke<RawBearerTokenSummaryDto[]>('remote_mcp_tokens_list');
    targetId = pickActiveToken(Array.isArray(tokens) ? tokens : [], kind)?.id ?? null;
  }
  const created = targetId
    ? await invoke<RawCreatedBearerTokenDto>('remote_mcp_token_rotate', { id: targetId })
    : await invoke<RawCreatedBearerTokenDto>('remote_mcp_token_create', {
        label: kind === 'maint' ? '维护专用令牌' : '标准令牌',
        scope: kind === 'maint' ? 'mcp:maint' : 'mcp:standard',
      });
  if (kind === 'maint') {
    lastActiveMaintTokenId = created.id;
    lastMaintTokenPreview = maskToken(created.token);
  } else {
    lastActiveTokenId = created.id;
    lastTokenPreview = maskToken(created.token);
  }
  const state = await fetchLiveTunnelState();
  return { state, token: created.token };
}

export async function revokeTunnelBearerToken(
  kind: 'standard' | 'maint' = 'standard',
): Promise<TunnelStateDto> {
  if (!isTauriDesktop()) {
    const cur = readPreviewState();
    return writePreviewState({
      ...cur,
      mcp: kind === 'maint'
        ? { ...cur.mcp, hasMaintBearerToken: false, maintTokenPreview: null }
        : { ...cur.mcp, hasBearerToken: false, tokenPreview: null, tokenCreatedAt: null },
    });
  }
  const invoke = requireInvoke();
  let targetId = kind === 'maint' ? lastActiveMaintTokenId : lastActiveTokenId;
  if (!targetId) {
    const tokens = await invoke<RawBearerTokenSummaryDto[]>('remote_mcp_tokens_list');
    targetId = pickActiveToken(Array.isArray(tokens) ? tokens : [], kind)?.id ?? null;
  }
  if (targetId) {
    await invoke<boolean>('remote_mcp_token_revoke', { id: targetId });
  }
  if (kind === 'maint') {
    lastActiveMaintTokenId = null;
    lastMaintTokenPreview = null;
  } else {
    lastActiveTokenId = null;
    lastTokenPreview = null;
  }
  return fetchLiveTunnelState();
}

export async function clearTunnelAuditLogs(): Promise<TunnelStateDto> {
  if (!isTauriDesktop()) {
    const cur = readPreviewState();
    return writePreviewState({ ...cur, auditLogs: [] });
  }
  const invoke = requireInvoke();
  await invoke('tunnel_logs_clear');
  return fetchLiveTunnelState();
}
