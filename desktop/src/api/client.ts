import type {
  AgentWorkspaceGroup,
  AppSettings,
  DotWakeSettings,
  GitGraph,
  GitRepo,
  GitScanResult,
  GitShow,
  GitStatus,
  GraphMemoryEdge,
  GraphMemoryNode,
  HandoverItem,
  LogEntry,
  MediaState,
  MemberProfileMap,
  MemoryRuntimeMetrics,
  OfficeAlert,
  OfficeImageAttachment,
  OfficeMember,
  OfficeMessage,
  OfficeTask,
  PermanentMemo,
  PoolKind,
  PoolMemoryItem,
  ServiceId,
  ServiceStatusItem,
} from './types';

// ── Tauri IPC helpers ────────────────────────────────────────────────────────

interface TauriInvoke {
  <T = unknown>(cmd: string, args?: Record<string, unknown>): Promise<T>;
}

function getTauriInvoke(): TauriInvoke | null {
  const w = window as unknown as {
    __TAURI__?: { core?: { invoke?: TauriInvoke } };
  };
  return w.__TAURI__?.core?.invoke ?? null;
}

export interface InstanceConfig {
  controlPort: number;
  officePort: number;
  memoryPort: number;
  biliPort: number;
  douyinPort: number;
  /**
   * Git 板块端口（2026-12-09 新增）。
   *
   * ⚠️ 必须带上：后端 `resolve_service_port("git")` 读这个字段，
   * 前端 `backend_request('git', …)` 靠它拼 URL。缺了就是 0 或反序列化失败，
   * Git 页拿不到数据（表现为「里面是空的」）。
   */
  gitPort: number;
  dataRoot: string;
  modelsRoot: string;
}

export interface WorkspacePaths {
  workspaceRoot: string;
  dataDir: string;
  modelsDir: string;
  logsDir: string;
}

export interface ProxyResponse<T = Record<string, unknown>> {
  ok: boolean;
  status: number;
  data: T | null;
  text: string | null;
  error: string | null;
}

export interface ShellResult {
  ok: boolean;
  code: number;
  stdout: string;
  stderr: string;
}

export async function requestBackend<T = Record<string, unknown>>(
  service: ServiceId,
  path: string,
  opts?: {
    method?: 'GET' | 'POST' | 'DELETE' | 'PUT';
    body?: unknown;
    headers?: Record<string, string>;
    withInternalToken?: boolean;
    binaryBase64?: boolean;
    timeoutMs?: number;
  },
): Promise<ProxyResponse<T>> {
  const invoke = getTauriInvoke();
  if (invoke) {
    try {
      return await invoke<ProxyResponse<T>>('backend_request', {
        service,
        method: opts?.method ?? 'GET',
        path,
        body: opts?.body ?? null,
        headers: opts?.headers ?? null,
        withInternalToken: opts?.withInternalToken ?? false,
        binaryBase64: opts?.binaryBase64 ?? false,
        timeoutMs: opts?.timeoutMs ?? 10000,
      });
    } catch (e) {
      return { ok: false, status: 0, data: null, text: null, error: String(e) };
    }
  }

  // Fallback for browser-only Vite preview
  const controller = new AbortController();
  const timer = window.setTimeout(() => controller.abort(), opts?.timeoutMs ?? 8000);
  try {
    const normalizedPath = path.startsWith('/') ? path : `/${path}`;
    const res = await fetch(`/proxy/${service}${normalizedPath}`, {
      method: opts?.method ?? 'GET',
      headers: {
        ...(opts?.body ? { 'Content-Type': 'application/json' } : {}),
        ...(opts?.headers ?? {}),
      },
      body: opts?.body ? JSON.stringify(opts.body) : undefined,
      signal: controller.signal,
    });
    if (opts?.binaryBase64) {
      if (!res.ok) {
        return { ok: false, status: res.status, data: null, text: await res.text(), error: `HTTP ${res.status}` };
      }
      const blob = await res.blob();
      const dataUrl = await new Promise<string>((resolve) => {
        const reader = new FileReader();
        reader.onloadend = () => resolve(String(reader.result || ''));
        reader.readAsDataURL(blob);
      });
      return {
        ok: true,
        status: res.status,
        data: { dataUrl } as unknown as T,
        text: null,
        error: null,
      };
    }
    const text = await res.text();
    let data: T | null = null;
    try {
      data = JSON.parse(text) as T;
    } catch {
      data = null;
    }
    const err = !res.ok
      ? ((data as Record<string, unknown> | null)?.error as string | undefined) || `HTTP ${res.status}`
      : null;
    return { ok: res.ok, status: res.status, data, text, error: err };
  } catch (e) {
    return { ok: false, status: 0, data: null, text: null, error: String(e) };
  } finally {
    window.clearTimeout(timer);
  }
}

export async function getInstanceConfig(): Promise<InstanceConfig | null> {
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  try {
    return await invoke<InstanceConfig>('get_instance_config');
  } catch {
    return null;
  }
}

export async function setInstanceConfig(config: InstanceConfig): Promise<InstanceConfig | null> {
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  try {
    return await invoke<InstanceConfig>('set_instance_config', { config });
  } catch {
    return null;
  }
}

export interface QuickStartStatus {
  modelsDir: string;
  dataDir: string;
  controlPort: number;
  isPortable: boolean;
  onnxModelExists: boolean;
  tokenizerExists: boolean;
  modelReady: boolean;
  onnxRuntimePath: string | null;
  mcpBinPath: string;
  mcpBinExists: boolean;
  controlLive: boolean;
  connectedHosts: number;
  registeredAgents: string[];
  hostConnected: boolean;
  douyinCliFound: boolean;
}

export async function getQuickStartStatus(): Promise<QuickStartStatus | null> {
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  try {
    return await invoke<QuickStartStatus>('get_quick_start_status');
  } catch {
    return null;
  }
}

export async function openModelsDir(): Promise<string | null> {
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  try {
    return await invoke<string>('open_models_dir');
  } catch {
    return null;
  }
}

export async function resolveWorkspacePaths(): Promise<WorkspacePaths | null> {
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  try {
    return await invoke<WorkspacePaths>('resolve_workspace_paths');
  } catch {
    return null;
  }
}

export async function runShellCommand(command: string, cwd?: string): Promise<ShellResult> {
  const invoke = getTauriInvoke();
  if (!invoke) {
    return {
      ok: false,
      code: -1,
      stdout: '',
      stderr: '当前为纯浏览器预览模式，受管终端命令需在 Tauri 桌面端内运行。',
    };
  }
  try {
    return await invoke<ShellResult>('run_shell_command', { command, cwd: cwd ?? null });
  } catch (e) {
    return { ok: false, code: -1, stdout: '', stderr: String(e) };
  }
}

export async function readDotWakeConfig(): Promise<DotWakeSettings | null> {
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  try {
    const raw = await invoke<Partial<DotWakeSettings>>('read_dot_wake_config');
    return {
      enabled: Boolean(raw.enabled),
      from: raw.from ?? '',
      to: raw.to ?? '',
      clientId: raw.clientId ?? '',
      clientSecret: raw.clientSecret ?? '',
      refreshToken: raw.refreshToken ?? '',
    };
  } catch {
    return null;
  }
}

export async function writeDotWakeConfig(payload: DotWakeSettings): Promise<boolean> {
  const invoke = getTauriInvoke();
  if (!invoke) return false;
  try {
    await invoke('write_dot_wake_config', { payload });
    return true;
  } catch {
    return false;
  }
}

// ── 窗口偏好（关闭最小化到托盘）───────────────────────────────────────────
// 2026-12-09：原先设置页这个开关只存在前端 state，重启即回默认值，
// 而 Rust 侧关窗口无条件 hide ⇒ 开关形同虚设。现在落盘到 desktop/window-prefs.json，
// Rust 关窗口时读它决定隐藏还是真关。

export async function readWindowPrefs(): Promise<{ minimizeToTray: boolean } | null> {
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  try {
    const raw = await invoke<{ minimizeToTray?: boolean }>('read_window_prefs');
    return { minimizeToTray: raw?.minimizeToTray !== false };
  } catch {
    return null;
  }
}

export async function writeWindowPrefs(minimizeToTray: boolean): Promise<boolean> {
  const invoke = getTauriInvoke();
  if (!invoke) return false;
  try {
    await invoke('write_window_prefs', { payload: { minimizeToTray } });
    return true;
  } catch {
    return false;
  }
}

export async function openExternalPath(path: string): Promise<boolean> {
  const invoke = getTauriInvoke();
  if (!invoke) return false;
  try {
    await invoke('open_external_path', { path });
    return true;
  } catch {
    return false;
  }
}

const PROFILES_STORAGE_KEY = 'uc.memberProfiles.v1';
const imageDataUrlCache = new Map<string, string>();

export async function readMemberProfiles(): Promise<MemberProfileMap> {
  const invoke = getTauriInvoke();
  if (invoke) {
    try {
      const res = await invoke<MemberProfileMap>('read_member_profiles');
      if (res && typeof res === 'object') return res;
    } catch {
      // fallback to localStorage
    }
  }
  try {
    const raw = window.localStorage.getItem(PROFILES_STORAGE_KEY);
    return raw ? (JSON.parse(raw) as MemberProfileMap) : {};
  } catch {
    return {};
  }
}

export async function writeMemberProfiles(profiles: MemberProfileMap): Promise<boolean> {
  try {
    window.localStorage.setItem(PROFILES_STORAGE_KEY, JSON.stringify(profiles));
  } catch {
    // ignore storage quota errors
  }
  const invoke = getTauriInvoke();
  if (!invoke) return true;
  try {
    await invoke('write_member_profiles', { payload: profiles });
    return true;
  } catch {
    return false;
  }
}

export async function saveMemberAvatar(
  memberId: string,
  dataUrl: string,
): Promise<{ ok: boolean; path?: string; dataUrl: string }> {
  const invoke = getTauriInvoke();
  if (invoke) {
    try {
      const res = await invoke<{ ok?: boolean; path?: string; dataUrl?: string }>('save_member_avatar', {
        memberId,
        dataBase64: dataUrl,
      });
      return { ok: true, path: res?.path, dataUrl: res?.dataUrl || dataUrl };
    } catch {
      return { ok: false, dataUrl };
    }
  }
  return { ok: true, dataUrl };
}

export async function clearMemberAvatar(memberId: string): Promise<void> {
  const invoke = getTauriInvoke();
  if (!invoke) return;
  try {
    await invoke('clear_member_avatar', { memberId });
  } catch {
    // ignore
  }
}

export async function updateAgentNick(
  agentId: string,
  nick: string,
): Promise<{ ok: boolean; error?: string }> {
  const clean = nick.trim();
  if (!clean) return { ok: false, error: '昵称不能为空' };
  const res = await requestBackend('control', '/agents', {
    method: 'POST',
    body: { id: agentId, nick: clean },
    withInternalToken: true,
  });
  return { ok: res.ok, error: res.error ?? undefined };
}

export async function saveOfficeMd(
  filename: string,
  content: string,
): Promise<{ path: string; name: string } | null> {
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  try {
    const res = await invoke<{ ok?: boolean; path?: string; name?: string }>('save_office_md', {
      filename,
      content,
    });
    if (res?.path) return { path: res.path, name: res.name || filename };
  } catch {
    // ignore
  }
  return null;
}

export async function readOfficeMd(path: string): Promise<string | null> {
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  try {
    return await invoke<string>('read_office_md', { path });
  } catch {
    return null;
  }
}

export async function saveOfficeImage(
  dataUrl: string,
  filename: string,
): Promise<OfficeImageAttachment> {
  const invoke = getTauriInvoke();
  if (invoke) {
    try {
      const saved = await invoke<{ path: string; name: string }>('save_office_image', {
        dataBase64: dataUrl,
        filename,
      });
      if (saved?.path) {
        imageDataUrlCache.set(saved.path, dataUrl);
        return { path: saved.path, name: saved.name || filename, dataUrl };
      }
    } catch {
      // fallback to memory-only dataUrl
    }
  }
  return { path: filename, name: filename, dataUrl };
}

export async function readImageDataUrl(path: string): Promise<string | null> {
  if (!path) return null;
  if (path.startsWith('data:image/')) return path;
  const cached = imageDataUrlCache.get(path);
  if (cached) return cached;
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  try {
    const dataUrl = await invoke<string>('read_image_data_url', { path });
    if (dataUrl) imageDataUrlCache.set(path, dataUrl);
    return dataUrl;
  } catch {
    return null;
  }
}

// ── Name & formatting helpers ────────────────────────────────────────────────

const AGENT_DISPLAY_MAP: Record<string, { name: string; short: string }> = {
  boss: { name: '派发者', short: '我' },
  user: { name: '派发者', short: '我' },
};

export function formatAgentName(id: string): string {
  return AGENT_DISPLAY_MAP[id.toLowerCase()]?.name ?? id;
}

export function formatAgentShort(id: string): string {
  return AGENT_DISPLAY_MAP[id.toLowerCase()]?.short ?? id.slice(0, 1).toUpperCase();
}

function formatCompactTime(raw?: string | number | null): string {
  if (!raw) return '';
  if (typeof raw === 'number') {
    const d = new Date(raw > 1e12 ? raw : raw * 1000);
    if (!Number.isNaN(d.getTime())) {
      return d.toTimeString().slice(0, 5);
    }
  }
  const s = String(raw).trim();
  // 20261206190343 -> 19:03
  if (/^\d{14}$/.test(s)) {
    return `${s.slice(8, 10)}:${s.slice(10, 12)}`;
  }
  // ISO timestamp -> HH:MM
  if (s.includes('T') && s.length >= 16) {
    const d = new Date(s);
    if (!Number.isNaN(d.getTime())) {
      return d.toTimeString().slice(0, 5);
    }
    return s.slice(11, 16);
  }
  return s.slice(0, 16);
}

// ── Control (Supervisor) API ─────────────────────────────────────────────────

export interface BootProbeResult {
  live: boolean;
  instanceId?: string;
  dataRoot?: string;
  services: ServiceStatusItem[];
}

export async function probeBackendServices(): Promise<BootProbeResult> {
  const cfg = await getInstanceConfig();
  const ports = {
    control: cfg?.controlPort ?? 19395,
    office: cfg?.officePort ?? 8787,
    memory: cfg?.memoryPort ?? 19391,
    bili: cfg?.biliPort ?? 19394,
    douyin: cfg?.douyinPort ?? 19396,
  };

  const res = await requestBackend<Record<string, unknown>>('control', '/status', { timeoutMs: 2500 });
  if (res.ok && res.data) {
    const rawServices = (res.data.services ?? {}) as Record<
      string,
      { phase?: string; port?: number; pid?: number | null }
    >;
    const mapPhase = (p?: string): ServiceStatusItem['phase'] => {
      if (p === 'ready' || p === 'running') return 'ready';
      if (p === 'starting') return 'starting';
      if (p === 'error' || p === 'crashed' || p === 'failed') return 'error';
      return 'stopped';
    };
    return {
      live: true,
      instanceId: typeof res.data.instanceId === 'string' ? res.data.instanceId : undefined,
      dataRoot: typeof res.data.dataRoot === 'string' ? res.data.dataRoot : undefined,
      services: [
        { id: 'control', label: '控制面', phase: 'ready', port: ports.control },
        {
          id: 'office',
          label: '办公室',
          phase: mapPhase(rawServices.office?.phase),
          port: rawServices.office?.port ?? ports.office,
          pid: rawServices.office?.pid,
        },
        {
          id: 'memory',
          label: '记忆库',
          phase: mapPhase(rawServices.memory?.phase),
          port: rawServices.memory?.port ?? ports.memory,
          pid: rawServices.memory?.pid,
        },
        {
          id: 'bili',
          label: 'B站',
          phase: mapPhase(rawServices.bili?.phase),
          port: rawServices.bili?.port ?? ports.bili,
          pid: rawServices.bili?.pid,
        },
        {
          id: 'douyin',
          label: '抖音',
          phase: mapPhase(rawServices.douyin?.phase),
          port: rawServices.douyin?.port ?? ports.douyin,
          pid: rawServices.douyin?.pid,
        },
      ],
    };
  }

  return {
    live: false,
    services: [
      { id: 'control', label: '控制面', phase: 'stopped', port: ports.control },
      { id: 'office', label: '办公室', phase: 'stopped', port: ports.office },
      { id: 'memory', label: '记忆库', phase: 'stopped', port: ports.memory },
      { id: 'bili', label: 'B站', phase: 'stopped', port: ports.bili },
      { id: 'douyin', label: '抖音', phase: 'stopped', port: ports.douyin },
    ],
  };
}

export async function ensureAllServices(): Promise<{ ok: boolean; error?: string }> {
  const res = await requestBackend('control', '/ensure', { method: 'POST', timeoutMs: 15000 });
  return { ok: res.ok, error: res.error ?? undefined };
}

export async function stopAllServices(): Promise<{ ok: boolean; error?: string }> {
  const res = await requestBackend('control', '/stop', { method: 'POST', timeoutMs: 10000 });
  return { ok: res.ok, error: res.error ?? undefined };
}

export async function restartService(id: ServiceId): Promise<{ ok: boolean; error?: string }> {
  if (id === 'control') return { ok: false, error: '控制面不可自我重启' };
  const res = await requestBackend('control', '/retry', {
    method: 'POST',
    body: { service: id },
    timeoutMs: 15000,
  });
  return { ok: res.ok, error: res.error ?? undefined };
}

export async function fetchControlLogs(
  sinceSeq = 0,
  limit = 200,
): Promise<{ live: boolean; lines: LogEntry[]; lastSeq: number }> {
  const res = await requestBackend<{
    ok?: boolean;
    lines?: Array<{
      seq?: number;
      ts?: string | number;
      time?: string;
      service?: string;
      level?: string;
      message?: string;
      msg?: string;
      meta?: Record<string, unknown>;
    }>;
    lastSeq?: number;
  }>('control', `/logs?sinceSeq=${sinceSeq}&limit=${limit}`, { timeoutMs: 3000 });

  if (!res.ok || !res.data || !Array.isArray(res.data.lines)) {
    return { live: false, lines: [], lastSeq: sinceSeq };
  }

  const normalizeSvc = (s?: string): ServiceId => {
    if (s === 'office' || s === 'memory' || s === 'bili' || s === 'douyin' || s === 'control') return s;
    return 'control';
  };
  const normalizeLevel = (l?: string): LogEntry['level'] => {
    const up = (l ?? 'INFO').toUpperCase();
    if (up === 'ERROR' || up === 'ERR') return 'ERROR';
    if (up === 'WARN' || up === 'WARNING') return 'WARN';
    return 'INFO';
  };

  const lines: LogEntry[] = res.data.lines.map((r, idx) => ({
    seq: typeof r.seq === 'number' ? r.seq : sinceSeq + idx + 1,
    ts: formatCompactTime(r.ts ?? r.time) || new Date().toTimeString().slice(0, 8),
    service: normalizeSvc(r.service),
    level: normalizeLevel(r.level),
    message: String(r.message ?? r.msg ?? ''),
    meta: r.meta,
  }));

  return {
    live: true,
    lines,
    lastSeq: typeof res.data.lastSeq === 'number' ? res.data.lastSeq : sinceSeq,
  };
}

export async function fetchAgentWorkspaces(agentId: string): Promise<{
  ok: boolean;
  source?: string;
  updatedAt?: number;
  workspaces: AgentWorkspaceGroup[];
  error?: string;
}> {
  const res = await requestBackend<{
    ok?: boolean;
    source?: string;
    updatedAt?: number;
    workspaces?: AgentWorkspaceGroup[];
    error?: string;
  }>('control', `/agents/${encodeURIComponent(agentId)}/workspaces`, {
    withInternalToken: true,
    timeoutMs: 4500,
  });
  if (!res.ok || !res.data) {
    return { ok: false, workspaces: [], error: res.error ?? '无法拉取工作区与会话列表' };
  }
  const workspaces = Array.isArray(res.data.workspaces) ? res.data.workspaces : [];
  return {
    ok: res.data.ok !== false,
    source: res.data.source,
    updatedAt: res.data.updatedAt,
    workspaces,
    error: res.data.error,
  };
}

export async function setOfficeBinding(
  agentId: string,
  sessionId: string,
  workspace?: string,
): Promise<{ ok: boolean; error?: string }> {
  // 1. Register session first so newly picked host sessions are recognized by control plane
  await requestBackend('control', '/sessions', {
    method: 'POST',
    body: {
      agentId,
      sessionId,
      ...(workspace ? { workspace } : {}),
    },
    withInternalToken: true,
    timeoutMs: 3000,
  });

  // 2. Read current binding expectedVersion for optimistic concurrency
  let expectedVersion = 0;
  const bRes = await requestBackend<{
    bindings?: Array<{ agentId?: string; purpose?: string; version?: number }>;
  }>('control', '/bindings', { withInternalToken: true, timeoutMs: 2500 });
  if (bRes.ok && Array.isArray(bRes.data?.bindings)) {
    const cur = bRes.data.bindings.find((b) => b.agentId === agentId && b.purpose === 'office');
    if (cur && typeof cur.version === 'number') expectedVersion = cur.version;
  }

  // 3. Bind office session
  const res = await requestBackend<{ ok?: boolean; error?: string }>('control', '/bindings', {
    method: 'POST',
    body: {
      agentId,
      sessionId,
      purpose: 'office',
      ...(workspace ? { workspace } : {}),
      expectedVersion,
    },
    withInternalToken: true,
  });
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

export async function clearOfficeBinding(agentId: string): Promise<{ ok: boolean; error?: string }> {
  const res = await requestBackend('control', `/bindings?agentId=${encodeURIComponent(agentId)}&purpose=office`, {
    method: 'DELETE',
    withInternalToken: true,
  });
  return { ok: res.ok, error: res.error ?? undefined };
}

// ── Office API ───────────────────────────────────────────────────────────────

export async function officeCall<T = Record<string, unknown>>(
  tool: string,
  args: Record<string, unknown> = {},
  memberId = 'boss',
): Promise<ProxyResponse<{ ok?: boolean; data?: T; error?: string } & T>> {
  return requestBackend('office', '/api/call', {
    method: 'POST',
    body: { memberId, tool, args },
    withInternalToken: true,
    timeoutMs: 8000,
  });
}

export async function fetchOfficeMessages(
  limit = 40,
  beforeSeq?: number,
): Promise<{ live: boolean; messages: OfficeMessage[]; hasMore: boolean }> {
  const args: Record<string, unknown> = { limit };
  if (typeof beforeSeq === 'number' && beforeSeq > 0) {
    args.before = beforeSeq;
  }
  const res = await officeCall<{
    count?: number;
    messages?: Array<{
      seq?: number;
      id?: string;
      source?: string;
      to?: string[];
      type?: string;
      time?: string;
      data?: {
        text?: string;
        title?: string;
        message?: string;
        attachments?: Array<string | { path?: string; name?: string; kind?: string; dataUrl?: string }>;
      };
      text?: string;
    }>;
  }>('read_messages', args);

  const rawList = res.data?.data?.messages ?? res.data?.messages;
  if (!res.ok || !Array.isArray(rawList)) {
    return { live: false, messages: [], hasMore: false };
  }

  const imagePathRegex = /\[图片:\s*([^\]]+?)\]|([A-Za-z]:\\[^\s"'`<>|]+\.(?:png|jpe?g|webp|gif|bmp))/gi;

  const parsed: OfficeMessage[] = rawList
    .map((m, idx) => {
      const source = String(m.source ?? 'unknown');
      const isBoss = source === 'boss' || source === 'user' || source === 'human';
      const rawText = String(m.data?.text ?? m.data?.message ?? m.text ?? '');
      const rawType = String(m.type ?? 'chat.message');
      const type: OfficeMessage['type'] =
        rawType === 'task.assign' || rawType === 'task.status' || rawType === 'task.ack'
          ? rawType
          : 'chat.message';

      const images: OfficeImageAttachment[] = [];
      const seenPaths = new Set<string>();
      const pushImg = (p: string, name?: string, dataUrl?: string) => {
        const clean = p.trim();
        if (!clean || seenPaths.has(clean)) return;
        seenPaths.add(clean);
        const base = name || clean.split(/[\\/]/).pop() || 'image.png';
        images.push({ path: clean, name: base, dataUrl });
      };

      if (Array.isArray(m.data?.attachments)) {
        for (const att of m.data.attachments) {
          if (typeof att === 'string') {
            if (/\.(png|jpe?g|webp|gif|bmp)$/i.test(att)) pushImg(att);
          } else if (att && typeof att === 'object' && att.path) {
            if (att.kind === 'image' || /\.(png|jpe?g|webp|gif|bmp)$/i.test(att.path)) {
              pushImg(att.path, att.name, att.dataUrl);
            }
          }
        }
      }

      let cleanedText = rawText;
      let match: RegExpExecArray | null;
      imagePathRegex.lastIndex = 0;
      while ((match = imagePathRegex.exec(rawText)) !== null) {
        const p = (match[1] ?? match[2] ?? '').trim();
        if (p) pushImg(p);
      }
      if (images.length > 0) {
        cleanedText = rawText.replace(/\n?\[图片:\s*[^\]]+\]/g, '').trim();
      }

      return {
        seq: typeof m.seq === 'number' ? m.seq : idx + 1,
        id: String(m.id ?? `msg-${m.seq ?? idx}`),
        source,
        sourceName: formatAgentName(source),
        to: Array.isArray(m.to) ? m.to.map(String) : ['@all'],
        type,
        text: cleanedText,
        images: images.length > 0 ? images : undefined,
        time: formatCompactTime(m.time),
        isBoss,
      };
    })
    .sort((a, b) => a.seq - b.seq);

  return {
    live: true,
    messages: parsed,
    hasMore: parsed.length >= limit && (parsed[0]?.seq ?? 1) > 1,
  };
}

export async function fetchOfficeMembers(): Promise<{ live: boolean; members: OfficeMember[] }> {
  const [memRes, ovRes] = await Promise.all([
    requestBackend<{
      ok?: boolean;
      data?: Array<{
        id?: string;
        memberId?: string;
        name?: string | null;
        nick?: string | null;
        online?: boolean;
        alive?: boolean;
        assignable?: boolean;
        busy?: boolean | string;
        workspace?: string;
        cwd?: string;
      }>;
      members?: Array<{
        id?: string;
        memberId?: string;
        name?: string;
        nick?: string;
        online?: boolean;
        alive?: boolean;
        assignable?: boolean;
        busy?: boolean | string;
        workspace?: string;
        cwd?: string;
      }> | Record<string, { name?: string; nick?: string; online?: boolean; alive?: boolean; busy?: boolean | string; workspace?: string }>;
    }>('office', '/api/members', { timeoutMs: 3000 }),
    requestBackend<{
      agents?: Array<{
        id: string;
        displayName?: string;
        nick?: string;
        officeBinding?: { sessionId?: string } | null;
      }>;
    }>('control', '/overview', { timeoutMs: 3000 }),
  ]);

  if (!memRes.ok && !ovRes.ok) {
    return { live: false, members: [] };
  }

  const bindings = new Map<string, string>();
  const ovNames = new Map<string, string>();
  if (ovRes.ok && Array.isArray(ovRes.data?.agents)) {
    for (const a of ovRes.data.agents) {
      if (a.officeBinding?.sessionId) {
        bindings.set(a.id, a.officeBinding.sessionId);
      }
      if (a.nick || a.displayName) {
        ovNames.set(a.id, a.nick || a.displayName || a.id);
      }
    }
  }

  const rawMap = new Map<string, { online: boolean; busy: boolean; workspace: string; name?: string }>();
  const rawList = Array.isArray(memRes.data?.data)
    ? memRes.data!.data
    : Array.isArray(memRes.data?.members)
      ? memRes.data!.members
      : null;

  if (rawList) {
    for (const m of rawList) {
      const id = String(m.id ?? m.memberId ?? '');
      if (!id) continue;
      const isBusy = typeof m.busy === 'string' ? m.busy !== 'idle' && m.busy !== '' : Boolean(m.busy);
      rawMap.set(id, {
        online: Boolean(m.online ?? m.alive ?? m.assignable),
        busy: isBusy,
        workspace: String(m.workspace ?? m.cwd ?? ''),
        name: (m.nick || m.name || undefined) ?? undefined,
      });
    }
  } else if (memRes.data?.members && typeof memRes.data.members === 'object') {
    for (const [id, m] of Object.entries(memRes.data.members)) {
      const isBusy = typeof m?.busy === 'string' ? m.busy !== 'idle' && m.busy !== '' : Boolean(m?.busy);
      rawMap.set(id, {
        online: Boolean(m?.online ?? m?.alive),
        busy: isBusy,
        workspace: String(m?.workspace ?? ''),
        name: m?.nick || m?.name,
      });
    }
  }

  // Dynamically discover ALL registered / online / bound agents (host-agnostic)
  const ignoredIds = new Set(['', 'boss', 'user', 'system', '@all']);
  const idSet = new Set<string>();
  for (const k of rawMap.keys()) if (!ignoredIds.has(k.toLowerCase())) idSet.add(k);
  for (const k of ovNames.keys()) if (!ignoredIds.has(k.toLowerCase())) idSet.add(k);
  for (const k of bindings.keys()) if (!ignoredIds.has(k.toLowerCase())) idSet.add(k);
  const dynamicIds = Array.from(idSet);
  const moods = await Promise.all(dynamicIds.map((id) => fetchMemberEmotion(id)));

  const emptyMood = {
    valence: 0,
    arousal: 0,
    dominance: 0,
    label: '暂无情绪记录',
    empty: true,
  };

  const result: OfficeMember[] = dynamicIds.map((id, idx) => {
    const liveInfo = rawMap.get(id);
    const emo = moods[idx];
    const resolvedName = liveInfo?.name || ovNames.get(id) || id;
    const sessionId = bindings.get(id) ?? '';
    return {
      id,
      name: resolvedName,
      short: resolvedName.slice(0, 1).toUpperCase() || id.slice(0, 1).toUpperCase(),
      online: liveInfo ? liveInfo.online : Boolean(sessionId),
      busy: liveInfo?.busy ?? false,
      workspace: liveInfo?.workspace || (sessionId ? `已绑定 ${sessionId.slice(0, 8)}` : '未绑定'),
      sessionId,
      mood: emo ?? emptyMood,
    };
  });

  // Sort online members first, then keep stable order
  result.sort((a, b) => Number(b.online) - Number(a.online));
  return { live: true, members: result };
}

export async function fetchMemberEmotion(agentId: string): Promise<OfficeMember['mood'] | null> {
  const res = await requestBackend<{
    ok?: boolean;
    empty?: boolean;
    note?: string;
    va?: { valence?: number; arousal?: number };
    dominance?: number;
    mood?: { v?: number; a?: number; label?: string; intensity?: number; ageMinutes?: number } | null;
    episodes?: number | { items?: Array<{ zh?: string; causeZh?: string; intensity?: number; ageMinutes?: number }> };
    episodeView?: {
      empty?: boolean;
      activeCount?: number;
      mood?: { label?: string; intensity?: number; ageMinutes?: number };
      items?: Array<{ zh?: string; causeZh?: string; intensity?: number; ageMinutes?: number }>;
    };
    state?: {
      valence?: number;
      arousal?: number;
      dominance?: number;
      intensity?: number;
      ageMinutes?: number;
      label?: string;
      mood?: string;
      v?: number;
      a?: number;
      d?: number;
    };
    valence?: number;
    arousal?: number;
    label?: string;
  }>('memory', `/emotion2/state?agent=${encodeURIComponent(agentId)}&view=items&maxItems=2`, {
    withInternalToken: true,
    timeoutMs: 2500,
  });
  if (!res.ok || !res.data) return null;

  const st = res.data.state ?? res.data;
  const v =
    typeof res.data.va?.valence === 'number'
      ? res.data.va.valence
      : typeof st.valence === 'number'
        ? st.valence
        : typeof (st as { v?: number }).v === 'number'
          ? (st as { v: number }).v
          : 0;
  const a =
    typeof res.data.va?.arousal === 'number'
      ? res.data.va.arousal
      : typeof st.arousal === 'number'
        ? st.arousal
        : typeof (st as { a?: number }).a === 'number'
          ? (st as { a: number }).a
          : 0;
  const d =
    typeof res.data.dominance === 'number'
      ? res.data.dominance
      : typeof st.dominance === 'number'
        ? st.dominance
        : typeof (st as { d?: number }).d === 'number'
          ? (st as { d: number }).d
          : 0;

  if (res.data.episodeView) {
    const view = res.data.episodeView;
    const top = view.items?.[0];
    if (view.empty || !top) {
      return {
        valence: 0,
        arousal: 0,
        dominance: 0,
        intensity: 0,
        label: '平静',
        empty: true,
      };
    }
    const extra = view.items?.[1]?.zh;
    return {
      valence: v,
      arousal: a,
      dominance: d,
      intensity: typeof top.intensity === 'number' ? top.intensity : undefined,
      ageMinutes: typeof top.ageMinutes === 'number' ? top.ageMinutes : undefined,
      label: top.zh || view.mood?.label || '平静',
      moodLabel: extra && extra !== top.zh ? `另有${extra}` : undefined,
      cause: top.causeZh || undefined,
      empty: false,
    };
  }

  if (res.data.empty) {
    return {
      valence: 0,
      arousal: 0,
      dominance: 0,
      label: '暂无情绪记录',
      empty: true,
    };
  }
  const legacyItems =
    typeof res.data.episodes === 'object' && res.data.episodes !== null
      ? res.data.episodes.items
      : undefined;
  const topEp = legacyItems?.[0];
  const moodLabel = res.data.mood?.label || undefined;
  const primaryLabel = topEp?.zh || moodLabel || String(st.label ?? '平稳');
  return {
    valence: v,
    arousal: a,
    dominance: d,
    label: primaryLabel,
    moodLabel: topEp?.zh && moodLabel && moodLabel !== topEp.zh ? moodLabel : undefined,
    cause: topEp?.causeZh || undefined,
    empty: false,
  };
}

export async function fetchOfficeTasks(): Promise<{ live: boolean; tasks: OfficeTask[] }> {
  const res = await officeCall<{
    tasks?: Array<{
      id?: string;
      subId?: string;
      title?: string;
      text?: string;
      owner?: string;
      from?: string;
      assignee?: string;
      to?: string | string[];
      status?: string;
      updatedAt?: string;
      time?: string;
    }>;
  }>('list_tasks', {});
  const list = res.data?.data?.tasks ?? res.data?.tasks;
  if (!res.ok || !Array.isArray(list)) {
    return { live: false, tasks: [] };
  }
  const mapStatus = (s?: string): OfficeTask['status'] => {
    if (s === 'done' || s === 'completed' || s === 'over') return 'done';
    if (s === 'cancelled' || s === 'canceled') return 'cancelled';
    if (s === 'blocked' || s === 'refused') return 'blocked';
    return 'running';
  };
  return {
    live: true,
    tasks: list.map((t, idx) => {
      const toRaw = Array.isArray(t.to) ? t.to[0] : t.to;
      return {
        id: String(t.subId ?? t.id ?? `task-${idx}`),
        title: String(t.title ?? t.text ?? '(无标题任务)').slice(0, 80),
        owner: formatAgentName(String(t.owner ?? t.from ?? 'boss')),
        assignee: formatAgentName(String(t.assignee ?? toRaw ?? 'unknown')),
        status: mapStatus(t.status),
        updatedAt: formatCompactTime(t.updatedAt ?? t.time),
      };
    }),
  };
}

export async function fetchOfficeAlerts(): Promise<{ live: boolean; alerts: OfficeAlert[] }> {
  const res = await officeCall<{
    alerts?: Array<{
      subId?: string;
      id?: string;
      agent?: string;
      memberId?: string;
      reason?: string;
      message?: string;
      time?: string;
    }>;
  }>('pending_alerts', {});
  const list = res.data?.data?.alerts ?? res.data?.alerts;
  if (!res.ok || !Array.isArray(list)) {
    return { live: false, alerts: [] };
  }
  return {
    live: true,
    alerts: list.map((a, idx) => ({
      subId: String(a.subId ?? a.id ?? `alert-${idx}`),
      agent: formatAgentName(String(a.agent ?? a.memberId ?? '系统')),
      reason: String(a.reason ?? a.message ?? '待处理告警'),
      time: formatCompactTime(a.time),
    })),
  };
}

function formatEnvelopeTime(d = new Date()): string {
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}${pad(d.getMonth() + 1)}${pad(d.getDate())}${pad(d.getHours())}${pad(d.getMinutes())}${pad(d.getSeconds())}`;
}

export async function sendOfficeMessage(
  text: string,
  to: string[],
  isTask: boolean,
  taskMeta?: { title?: string; timeoutMinutes?: number },
  images?: OfficeImageAttachment[],
): Promise<{ ok: boolean; error?: string }> {
  const normalizedTo = (to.length > 0 ? to : ['@all']).map((t) => (t === 'all' ? '@all' : t));
  const id = `uc-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  const rawTrimmed = text.trim();

  // Count effective body chars excluding @mentions, #seq refs, punctuation & whitespace; > 60 chars persists as office/md/ attachment
  const bodyForCount = rawTrimmed
    .replace(/@[\w\u4e00-\u9fa5-]+/g, '')
    .replace(/#\d+/g, '');
  const effectiveChars = Array.from(bodyForCount).filter((ch) => !/[\s\p{P}\p{S}]/u.test(ch)).length;
  const attachments: Array<Record<string, unknown>> = [];
  let mdRefLine = '';
  if (effectiveChars > 60) {
    const savedMd = await saveOfficeMd(`${id}.md`, rawTrimmed);
    if (savedMd) {
      attachments.push({ kind: 'md', path: savedMd.path, name: savedMd.name });
      mdRefLine = `[附件MD: ${savedMd.path}]`;
    }
  }
  if (images && images.length > 0) {
    for (const img of images) {
      attachments.push({ kind: 'image', path: img.path, name: img.name });
    }
  }

  const imageLines = (images ?? []).map((img) => `[图片: ${img.path}]`);
  const combinedText = [rawTrimmed, mdRefLine, ...imageLines].filter(Boolean).join('\n');
  const data: Record<string, unknown> = { text: combinedText || '[图片]' };
  if (attachments.length > 0) {
    data.attachments = attachments;
  }
  if (isTask) {
    data.title = taskMeta?.title || rawTrimmed.slice(0, 48) || '图片任务';
    if (taskMeta?.timeoutMinutes) data.timeoutMinutes = taskMeta.timeoutMinutes;
  }
  const envelope = {
    specversion: '1.0',
    id,
    source: 'boss',
    type: isTask ? 'task.assign' : 'chat.message',
    to: normalizedTo,
    time: formatEnvelopeTime(),
    data,
  };
  const res = await officeCall('send_message', { envelope }, 'boss');
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

export async function closeOfficeTask(subId: string, summary = '已在桌面端收口'): Promise<{ ok: boolean; error?: string }> {
  const res = await officeCall('over', { task: subId, reason: summary }, 'boss');
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

export async function reassignOfficeTask(
  subId: string,
  to: string,
  reason = '桌面端改派',
): Promise<{ ok: boolean; error?: string }> {
  const res = await officeCall('reassign', { subId, to, reason }, 'boss');
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

export async function ackOfficeAlert(subId: string): Promise<{ ok: boolean; error?: string }> {
  const res = await officeCall('ack_refuse_dead', { subId }, 'boss');
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

export async function wakeOfficeMember(memberId: string): Promise<{ ok: boolean; error?: string }> {
  const res = await officeCall('call_online', { target: memberId }, 'boss');
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

export async function kickOfficeMember(memberId: string): Promise<{ ok: boolean; error?: string }> {
  const res = await officeCall('kick_member', { target: memberId }, 'boss');
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

export async function fetchOfficeAddress(): Promise<string | null> {
  const res = await officeCall<{ address?: string }>('address', {}, 'boss');
  const addr = res.data?.data?.address ?? res.data?.address;
  return typeof addr === 'string' && addr.trim() ? addr.trim() : null;
}

export async function saveOfficeAddress(address: string): Promise<{ ok: boolean; error?: string }> {
  const res = await officeCall('address', { address }, 'boss');
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

export async function setOfficeDebug(enabled: boolean): Promise<{ ok: boolean; error?: string }> {
  const res = await officeCall('set_debug', { enabled }, 'boss');
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

// ── Memory API ───────────────────────────────────────────────────────────────

export async function fetchPermanentMemos(agentIds?: string[]): Promise<{ live: boolean; memos: PermanentMemo[] }> {
  let agents = (agentIds ?? []).map((s) => s.trim()).filter(Boolean);
  if (agents.length === 0) {
    const ov = await requestBackend<{ agents?: Array<{ id?: string }> }>('control', '/overview', {
      withInternalToken: true,
      timeoutMs: 2500,
    });
    if (ov.ok && Array.isArray(ov.data?.agents)) {
      agents = ov.data.agents
        .map((a) => String(a?.id ?? '').trim())
        .filter((id) => id && !['boss', 'user', 'system'].includes(id.toLowerCase()));
    }
  }
  const probeAgent = agents[0] || 'unclaimed';
  const [injectRes, userRes, ...agentResList] = await Promise.all([
    requestBackend<{
      builtinPrompts?: Array<{
        id?: string;
        title?: string;
        source?: string;
        locked?: boolean;
        countsAgainstBudget?: boolean;
        content?: string;
      }>;
    }>('memory', `/inject?agent=${encodeURIComponent(probeAgent)}`, { withInternalToken: true, timeoutMs: 3000 }),
    requestBackend<{
      ok?: boolean;
      items?: Array<{ id?: number; topic?: string; content?: string; updated_at?: string; updatedAt?: string }>;
    }>('memory', `/bucket/user?agent=${encodeURIComponent(probeAgent)}`, { withInternalToken: true, timeoutMs: 3000 }),
    ...agents.map((a) =>
      requestBackend<{
        ok?: boolean;
        items?: Array<{ id?: number; topic?: string; content?: string; updated_at?: string; updatedAt?: string }>;
      }>('memory', `/bucket/agent?agent=${encodeURIComponent(a)}`, {
        withInternalToken: true,
        timeoutMs: 3000,
      }),
    ),
  ]);

  const anyOk = injectRes.ok || userRes.ok || agentResList.some((r) => r.ok);
  if (!anyOk) return { live: false, memos: [] };

  const memos: PermanentMemo[] = [];
  if (injectRes.ok && Array.isArray(injectRes.data?.builtinPrompts)) {
    injectRes.data.builtinPrompts.forEach((bp, idx) => {
      if (!bp?.content) return;
      memos.push({
        id: -(idx + 1),
        owner: 'shared',
        // 内置条目用负 id，uid 加 builtin: 前缀保证跟真实桶的条目永不撞
        uid: `builtin:${idx + 1}`,
        topic: String(bp.title ?? '开场与协作规矩'),
        content: String(bp.content),
        updatedAt: '内置只读',
        locked: bp.locked !== false,
        source: String(bp.source ?? 'prompts/opening.md'),
        countsAgainstBudget: bp.countsAgainstBudget === true,
      });
    });
  }
  if (userRes.ok && Array.isArray(userRes.data?.items)) {
    for (const it of userRes.data.items) {
      const id = Number(it.id ?? memos.length + 1);
      memos.push({
        id,
        owner: 'shared',
        // 跨桶唯一键：user 桶和 agent 桶的 id 各自从 1 起，裸 id 会撞号
        uid: `shared:${id}`,
        topic: String(it.topic ?? '共有条目'),
        content: String(it.content ?? ''),
        updatedAt: formatCompactTime(it.updatedAt ?? it.updated_at) || '最近',
      });
    }
  }
  agents.forEach((agentId, idx) => {
    const r = agentResList[idx];
    if (r.ok && Array.isArray(r.data?.items)) {
      for (const it of r.data.items) {
        const id = Number(it.id ?? (idx + 1) * 1000 + memos.length + 1);
        memos.push({
          id,
          owner: agentId,
          uid: `${agentId}:${id}`,
          topic: String(it.topic ?? '永久条目'),
          content: String(it.content ?? ''),
          updatedAt: formatCompactTime(it.updatedAt ?? it.updated_at) || '最近',
        });
      }
    }
  });

  return { live: true, memos };
}

// ⚠️ 2026-12-09：limit 参数已不再使用 —— 请求不带 limit，后端全给。
//    保留形参是为了不改动调用方签名（MemoryPage 仍传 200，实际被忽略）。
export async function fetchPoolItems(_limit = 100): Promise<{ live: boolean; items: PoolMemoryItem[] }> {
  const [res, bufSummary] = await Promise.all([
    requestBackend<{
      ok?: boolean;
      items?: Array<{
        id?: number;
        author_id?: string;
        authorId?: string;
        author_name?: string;
        authorName?: string;
        workspace?: string;
        date?: string;
        event_kind?: string;
        kind?: string;
        tier?: string;
        heat?: number;
        // ⚠️ 2026-12-09 补：/pool 实际返回的是这三个（实测），原先类型里没声明
        //    ⇒ 读取处只能读 heat/date/created_at/updated_at，全是 undefined。
        heatPct?: number;
        eventAt?: number;
        mtime?: string;
        hits?: number;
        created_at?: string | number;
        updated_at?: string | number;
        body?: string;
        text?: string;
      }>;
    // ⚠️ 2026-12-09：不传 limit，让后端全给（库里实测竞争档 447 条）。
    //    原先传 200 而后端 clamp(1,200) ⇒ 只看得到 200 条，247 条拿不到。
    //    后端已放开上限（pool.rs 的 lim = limit.max(1)，http_api 不传 limit 时给 usize::MAX）。
    }>('memory', `/pool`, { timeoutMs: 8000 }),
    requestBackend<{
      ok?: boolean;
      total?: number;
      sinkPct?: number;
      groups?: Array<{ workspace?: string; kind?: string; n?: number }>;
    }>('memory', '/buffer', { timeoutMs: 4000 }),
  ]);

  if (!res.ok && !bufSummary.ok) {
    return { live: false, items: [] };
  }

  const validKinds: PoolKind[] = ['pitfall', 'work', 'fact', 'todo', 'rule', 'said'];
  const items: PoolMemoryItem[] = [];
  const seenIds = new Set<number>();

  if (res.ok && Array.isArray(res.data?.items)) {
    res.data.items.forEach((it, idx) => {
      const id = Number(it.id ?? idx + 1);
      if (seenIds.has(id)) return;
      seenIds.add(id);
      const rawKind = String(it.event_kind ?? it.kind ?? 'fact') as PoolKind;
      const kind: PoolKind = validKinds.includes(rawKind) ? rawKind : 'fact';
      const rawWs = String(it.workspace ?? '通用').trim();
      // ⚠️ 2026-12-09 修：原先只留路径末段（split 后 pop），实测 pool 里同时有
      //    `统一控制台` / `d:/统一控制台` / `d:/统一控制台-rust` —— 前两个末段相同
      //    ⇒ 被合并成同一项，不同工作区的记录混在一起。改为保留完整路径，
      //    只有「通用」这类无路径的值原样保留。
      const wsShort = rawWs || '通用';
      const authorId = String(it.authorId ?? it.author_id ?? '');
      const authorName = String(it.authorName ?? it.author_name ?? (authorId ? formatAgentName(authorId) : wsShort));
      // ⚠️ 2026-12-09 修：/pool 返回的键是 `heatPct`（实测 63.0），不是 `heat`。
      //    原先只读 it.heat ⇒ 永远 undefined ⇒ 恒走兜底 50 ⇒ 热度全显示 50%、
      //    红线分组 heat>=sinkPct 恒真、「按热度」排序等于没排。
      //    it.heat 保留给 /buffer 那半（它确实叫 heat），两条路都要认。
      const rawHeat = typeof it.heatPct === 'number' ? it.heatPct : typeof it.heat === 'number' ? it.heat : 50;
      const heat =
        rawHeat <= 1 && rawHeat > 0
          ? Math.round(rawHeat * 100)
          : Math.round(Math.min(100, Math.max(0, rawHeat)) * 10) / 10;
      // ⚠️ 2026-12-09 修：/pool 只给 `mtime`（日期串）和 `eventAt`（毫秒时间戳），
      //    没有 date / updated_at / created_at（实测键集：authorId authorName body
      //    eventAt heatPct id kind mtime workspace）。原先三个都读不到 ⇒ time 恒为
      //    「最近」、ts 用 Date.now()-idx*60000 伪造 ⇒ 「按时间」排序也是假的。
      const eventAt = typeof it.eventAt === 'number' && it.eventAt > 0 ? it.eventAt : null;
      const rawDate = it.date || formatCompactTime(it.updated_at ?? it.created_at) || (eventAt ? formatCompactTime(eventAt) : '') || String(it.mtime ?? '') || '最近';
      const parsedTs = Date.parse(String(it.updated_at ?? it.created_at ?? it.date ?? ''));
      const ts = !Number.isNaN(parsedTs) ? parsedTs : eventAt ?? (Number.isNaN(Date.parse(String(it.mtime ?? ''))) ? Date.now() - idx * 60000 : Date.parse(String(it.mtime)));
      items.push({
        id,
        authorId: authorId || wsShort,
        authorName,
        workspace: wsShort,
        kind,
        tier: it.tier === 'buffer' ? 'buffer' : 'dynamic',
        heat,
        hits: typeof it.hits === 'number' ? it.hits : 0,
        time: rawDate,
        ts,
        text: String(it.body ?? it.text ?? ''),
      });
    });
  }

  // ⚠️ 2026-12-09 放开：原先 slice(0,16) 只取前 16 组（实测有 19 组）、每组 limit=20
  //    ⇒ 缓冲档也看不全。现在全组全量：后端 /buffer 已放开 500 上限，不传 limit 给全量。
  const groups = Array.isArray(bufSummary.data?.groups) ? bufSummary.data!.groups : [];
  if (groups.length > 0) {
    const bufLists = await Promise.all(
      groups.map((g) => {
        const ws = encodeURIComponent(String(g.workspace ?? ''));
        const kd = encodeURIComponent(String(g.kind ?? ''));
        return requestBackend<{
          ok?: boolean;
          items?: Array<{
            id?: number;
            workspace?: string;
            kind?: string;
            body?: string;
            text?: string;
            event_at?: number;
            heat?: number;
          }>;
        }>('memory', `/buffer?workspace=${ws}&kind=${kd}`, { timeoutMs: 8000 });
      }),
    );

    bufLists.forEach((bl) => {
      if (!bl.ok || !Array.isArray(bl.data?.items)) return;
      for (const it of bl.data.items) {
        const id = Number(it.id ?? 0);
        if (!id || seenIds.has(id)) continue;
        seenIds.add(id);
        const rawKind = String(it.kind ?? 'fact') as PoolKind;
        const kind: PoolKind = validKinds.includes(rawKind) ? rawKind : 'fact';
        const rawWs = String(it.workspace ?? '通用').trim();
        // 同上：保留完整路径，避免同名末段合并
        const wsShort = rawWs || '通用';
        const rawHeat = typeof it.heat === 'number' ? it.heat : 15;
        const heat = Math.round(Math.min(29.9, Math.max(1, rawHeat)) * 10) / 10;
        const ts = typeof it.event_at === 'number' && it.event_at > 0 ? it.event_at : Date.now();
        const d = new Date(ts);
        const dateStr = !Number.isNaN(d.getTime())
          ? `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`
          : '待消化';
        items.push({
          id,
          authorId: wsShort,
          authorName: wsShort,
          workspace: wsShort,
          kind,
          tier: 'buffer',
          heat,
          hits: 0,
          time: dateStr,
          ts,
          text: String(it.body ?? it.text ?? ''),
        });
      }
    });
  }

  return { live: true, items };
}

function inferHandoverAuthor(
  rawAuthorId?: string | null,
  rawAuthorName?: string | null,
  _title?: string,
  _summary?: string,
): { id: string; name: string } {
  const aid = (rawAuthorId ?? '').trim().toLowerCase();
  if (aid) return { id: aid, name: rawAuthorName?.trim() || aid };
  return { id: 'other', name: rawAuthorName?.trim() || '未署名' };
}

// ⚠️ 2026-12-09 修：每类目只拉 limit=50 条，但后端 /list?categories=1 的 `n` 才是真实总数
//    （实测 dsh-vrchatwork n=146、DSH-data n=79、统一控制台 n=58，都只返 50 条）。
//    原先前端拿 items.length 当总数 ⇒ 成员卡显示 50 而实际有 146。
//    totals 返回后端真实 n，items 仍是已拉取的那批（列表只画得动 50 条）。
export async function fetchHandoverItems(): Promise<{
  live: boolean;
  items: HandoverItem[];
  totals: Record<string, number>;
  total: number;
}> {
  const catRes = await requestBackend<{
    categories?: Array<{ category?: string; name?: string; n?: number }>;
  }>('memory', '/list?domain=handover&categories=1', { timeoutMs: 4000 });

  if (!catRes.ok || !Array.isArray(catRes.data?.categories)) {
    return { live: false, items: [], totals: {}, total: 0 };
  }

  // 后端真实条数（key 用去掉「交接\」前缀的 workspace 名，跟 items 里的 workspace 对齐）
  const totals: Record<string, number> = {};
  let total = 0;
  for (const c of catRes.data.categories) {
    const cat = String(c.category ?? c.name ?? '');
    if (!cat) continue;
    const ws = cat.replace(/^交接[\\/]/, '').trim() || cat;
    const n = typeof c.n === 'number' ? c.n : 0;
    totals[ws] = n;
    total += n;
  }

  const cats = catRes.data.categories
    .map((c) => String(c.category ?? c.name ?? ''))
    .filter(Boolean);

  if (cats.length === 0) return { live: true, items: [], totals, total };

  const lists = await Promise.all(
    cats.map((cat) =>
      requestBackend<{
        items?: Array<{
          id?: number;
          title?: string;
          category?: string;
          summary?: string;
          mtime?: string;
          authorId?: string | null;
          authorName?: string | null;
        }>;
      }>('memory', `/list?domain=handover&category=${encodeURIComponent(cat)}`, {
        timeoutMs: 8000,
      }),
    ),
  );

  const items: HandoverItem[] = [];
  const seen = new Set<number>();

  cats.forEach((cat, idx) => {
    const workspace = cat.replace(/^交接[\\/]/, '').trim() || cat;
    const rawItems = lists[idx]?.data?.items ?? [];
    for (const it of rawItems) {
      const id = Number(it.id ?? 0);
      if (!id || seen.has(id)) continue;
      seen.add(id);
      const title = String(it.title ?? `交接 #${id}`);
      const summary = String(it.summary ?? '');
      const date = String(it.mtime ?? '');
      const parsedTs = Date.parse(date);
      const ts = !Number.isNaN(parsedTs) ? parsedTs : 0;
      const author = inferHandoverAuthor(it.authorId, it.authorName, title, summary);
      items.push({
        id,
        title,
        workspace,
        category: cat,
        authorId: author.id,
        authorName: author.name,
        date: date || '未知日期',
        ts,
        summary,
      });
    }
  });

  // Sort strictly newest first (date desc, then id desc for same-day precision)
  items.sort((a, b) => (b.ts !== a.ts ? b.ts - a.ts : b.id - a.id));
  return { live: true, items, totals, total };
}

/**
 * 向量图谱的真实语义布局（`GET /vector-graph`）。
 *
 * ⚠️ 2026-12-08 加：原来这个函数是拿 `/list` 的类目清单，用 golden-angle 螺旋算坐标、
 *    按类目顺序和字符串前缀连边 —— 一条向量都没用上，名字叫「向量图谱」而已。
 *    现在改成走 `/vector-graph`：后端取出真实的 512 维向量做 PCA 投影当坐标，
 *    按余弦相似度连边，图上的距离和连线才真的表示语义远近。
 *
 * 返回 null 表示这条新路不可用（后端没编 `onnx` 特性、库还没建向量、
 * 或者是旧版后端没这个路由），调用方据此回退到旧的类目布局。
 */
async function fetchVectorGraphLayout(
  targetTotal: number,
  dim: 2 | 3 = 2,
): Promise<{ nodes: GraphMemoryNode[]; edges: GraphMemoryEdge[]; empty: boolean; dim: number } | null> {
  const dimParam = dim === 3 ? '&dim=3' : '';
  const res = await requestBackend<{
    ok?: boolean;
    nodes?: Array<{
      id?: number;
      title?: string;
      category?: string;
      date?: string;
      status?: string;
      tier?: string;
      x?: number;
      y?: number;
      z?: number;
    }>;
    edges?: Array<{ src?: number; dst?: number; kind?: string; weight?: number }>;
    projection?: { dim?: number; method?: string };
  }>('memory', `/vector-graph?limit=${encodeURIComponent(String(targetTotal))}&neighbors=3&minScore=0.55${dimParam}`, {
    // ⚠️ 后端全量 2700+ 条时实测 300~400ms（多线程算边），超时要比它宽
    timeoutMs: 60000,
  });

  if (!res.ok || !res.data?.ok) return null;

  const rawNodes = res.data.nodes ?? [];
  const returnedDim = Number(res.data.projection?.dim ?? (dim === 3 ? 2 : 2));
  if (rawNodes.length === 0) {
    return { nodes: [], edges: [], empty: true, dim: returnedDim };
  }
  if (dim === 3) {
    // 3D 必须来自后端真实 3D 投影（含有限 z 坐标），绝不给 2D 坐标补随机 z
    const hasReal3D =
      returnedDim === 3 && rawNodes.every((n) => typeof n.z === 'number' && Number.isFinite(n.z));
    if (!hasReal3D) return null;
  }

  // 类目到 cluster 序号的映射：渲染层用 cluster 选配色，同类目同色
  const clusterOf = new Map<string, number>();
  const nodes: GraphMemoryNode[] = rawNodes.map((n) => {
    const id = Number(n.id ?? 0);
    const category = String(n.category ?? '');
    if (!clusterOf.has(category)) clusterOf.set(category, clusterOf.size);
    const x = Number(n.x);
    const y = Number(n.y);
    const z = typeof n.z === 'number' ? Number(n.z) : undefined;
    const title = String(n.title ?? `记忆 #${id}`);
    return {
      id,
      title: title.slice(0, 48),
      category,
      date: String(n.date ?? ''),
      // 后端不返回 heat，统一给中等值：渲染层用它微调节点半径，
      // 给常数不会让任何节点异常大或异常小
      heat: 50,
      tier: 'hot',
      x: Number.isFinite(x) ? x : 0.5,
      y: Number.isFinite(y) ? y : 0.5,
      ...(dim === 3 && z !== undefined && Number.isFinite(z) ? { z } : {}),
      cluster: clusterOf.get(category) ?? 0,
      markdown: `# ${title}`,
      attachments: [],
      // 遗忘区的条目也画出来，但要让渲染层能区分颜色
      status: typeof n.status === 'string' ? n.status : 'active',
      // 坐标来自后端投影，是权威布局 —— 渲染层必须锁住，不能再跑力导向
      layoutLocked: true,
    };
  });

  const validIds = new Set(nodes.map((n) => n.id));
  const kinds: GraphMemoryEdge['kind'][] = ['semantic', 'same_incident', 'same_cluster', 'abstract_of'];
  const edges: GraphMemoryEdge[] = [];
  for (const e of res.data.edges ?? []) {
    const src = Number(e.src);
    const dst = Number(e.dst);
    // 边只保留两端都在节点集里的：后端 limit 截断后可能有悬空边，
    // 渲染层的 nodeMap.get 会拿不到并直接跳过，这里先剔掉更省事
    if (!validIds.has(src) || !validIds.has(dst) || src === dst) continue;
    const rawKind = String(e.kind ?? 'semantic');
    const kind = (kinds as string[]).includes(rawKind) ? (rawKind as GraphMemoryEdge['kind']) : 'semantic';
    const w = Number(e.weight);
    edges.push({ src, dst, kind, weight: Number.isFinite(w) ? Math.max(0, Math.min(1, w)) : 0.5 });
  }

  return { nodes, edges, empty: false, dim: returnedDim };
}

/**
 * 获取 3D 向量图谱（`GET /vector-graph?dim=3`）。
 * 按维度与 2D 独立请求；绝不给 2D 坐标伪造随机 z。
 */
export async function fetchMemoryGraph3D(targetTotal = 20000): Promise<{
  live: boolean;
  nodes: GraphMemoryNode[];
  edges: GraphMemoryEdge[];
  reason?: string;
}> {
  const viaVector = await fetchVectorGraphLayout(targetTotal, 3).catch(() => null);
  if (!viaVector) {
    return {
      live: false,
      nodes: [],
      edges: [],
      reason: '后端暂不支持 3D 向量投影或记忆库离线',
    };
  }
  return { live: true, nodes: viaVector.nodes, edges: viaVector.edges };
}

export async function fetchMemoryGraph(targetTotal = 20000): Promise<{
  live: boolean;
  nodes: GraphMemoryNode[];
  edges: GraphMemoryEdge[];
}> {
  // 优先走真实的向量语义布局；不可用再退回原来的类目螺旋布局
  const viaVector = await fetchVectorGraphLayout(targetTotal).catch(() => null);
  if (viaVector && viaVector.nodes.length > 0) {
    return { live: true, nodes: viaVector.nodes, edges: viaVector.edges };
  }

  const catRes = await requestBackend<{
    ok?: boolean;
    categories?: Array<{ category?: string; name?: string; count?: number; n?: number }>;
  }>('memory', '/list?domain=memory&categories=1', { timeoutMs: 4000 });

  if (!catRes.ok || !catRes.data) {
    return { live: false, nodes: [], edges: [] };
  }

  // Skip 竞争档 (belongs to Competition Pool tab) so Vector Graph shows real static-layer knowledge clusters
  const rawCats = (catRes.data.categories ?? [])
    .map((c) => ({
      name: String(c.category ?? c.name ?? ''),
      count: Number(c.n ?? c.count ?? 1),
    }))
    .filter((c) => Boolean(c.name) && c.name !== '竞争档')
    .slice(0, 20);

  if (rawCats.length === 0) {
    return { live: true, nodes: [], edges: [] };
  }

  // Allocate per-category quota proportionally by sqrt(count) with breathing room
  const weights = rawCats.map((c) => Math.sqrt(Math.max(1, c.count)));
  const weightSum = weights.reduce((a, b) => a + b, 0) || 1;
  const quotas = rawCats.map((c, idx) =>
    Math.min(c.count, Math.max(4, Math.min(14, Math.round((weights[idx] / weightSum) * targetTotal)))),
  );

  const lists = await Promise.all(
    rawCats.map((cat, idx) =>
      requestBackend<{
        ok?: boolean;
        items?: Array<{
          id?: number;
          title?: string;
          category?: string;
          summary?: string;
          tier?: string;
          heat?: number;
          body?: string;
          text?: string;
          mtime?: string;
          created_at?: string;
          updated_at?: string;
        }>;
      }>('memory', `/list?domain=memory&category=${encodeURIComponent(cat.name)}&limit=${quotas[idx]}`, {
        timeoutMs: 5000,
      }),
    ),
  );

  const nodes: GraphMemoryNode[] = [];
  const edges: GraphMemoryEdge[] = [];
  const seen = new Set<number>();
  const clusterHubs: Array<{ id: number; cat: string; topDomain: string }> = [];

  // Golden-angle spiral distribution for organic galaxy layout across all categories
  const goldenAngle = 2.399963229728653;

  rawCats.forEach((cat, clusterIdx) => {
    const items = lists[clusterIdx]?.data?.items ?? [];
    if (items.length === 0) return;

    const rNorm = 0.08 + 0.36 * Math.sqrt((clusterIdx + 0.5) / rawCats.length);
    const theta = clusterIdx * goldenAngle;
    const cx = 0.5 + Math.cos(theta) * rNorm * 1.15;
    const cy = 0.5 + Math.sin(theta) * rNorm * 0.92;
    const clusterIds: number[] = [];

    items.forEach((it, idx) => {
      const id = Number(it.id ?? clusterIdx * 10000 + idx + 1);
      if (seen.has(id)) return;
      seen.add(id);
      clusterIds.push(id);

      const subAngle = idx * goldenAngle;
      const spread = idx === 0 ? 0 : 0.025 + Math.sqrt(idx) * 0.018;
      const rawHeat = typeof it.heat === 'number' ? it.heat : Math.max(24, 92 - idx * 2);
      const heat = rawHeat <= 1 && rawHeat > 0 ? Math.round(rawHeat * 100) : Math.round(Math.min(100, Math.max(15, rawHeat)));
      const summary = String(it.summary ?? it.body ?? it.text ?? '');
      const title = String(it.title ?? summary.split('\n')[0] ?? `记忆 #${id}`).slice(0, 48);

      nodes.push({
        id,
        title,
        category: String(it.category ?? cat.name),
        date: String(it.mtime ?? formatCompactTime(it.updated_at ?? it.created_at) ?? '最近'),
        heat,
        tier: it.tier === 'cold' ? 'cold' : 'hot',
        x: Math.min(0.95, Math.max(0.05, cx + Math.cos(subAngle) * spread)),
        y: Math.min(0.94, Math.max(0.06, cy + Math.sin(subAngle) * spread)),
        cluster: clusterIdx,
        markdown: summary ? `# ${title}\n\n${summary}` : `# ${title}`,
        attachments: [],
      });
    });

    if (clusterIds.length > 0) {
      const hubId = clusterIds[0];
      const topDomain = cat.name.split(/[\\/]/)[0] || cat.name;
      clusterHubs.push({ id: hubId, cat: cat.name, topDomain });

      // Connect cluster members to hub + light ring chain for organic mesh
      for (let i = 1; i < clusterIds.length; i++) {
        edges.push({
          src: hubId,
          dst: clusterIds[i],
          kind: i <= 3 ? 'same_incident' : 'same_cluster',
          weight: i <= 3 ? 0.85 : 0.65,
        });
        if (i > 1 && i % 3 === 0) {
          edges.push({
            src: clusterIds[i - 1],
            dst: clusterIds[i],
            kind: 'same_cluster',
            weight: 0.5,
          });
        }
      }
    }
  });

  // Semantic bridges: link categories sharing the same top domain (e.g. 外部工具\*) + spiral neighbor bridges
  for (let i = 0; i < clusterHubs.length; i++) {
    const a = clusterHubs[i];
    if (i + 1 < clusterHubs.length) {
      edges.push({ src: a.id, dst: clusterHubs[i + 1].id, kind: 'semantic', weight: 0.4 });
    }
    for (let j = i + 1; j < clusterHubs.length; j++) {
      const b = clusterHubs[j];
      if (a.topDomain === b.topDomain) {
        edges.push({ src: a.id, dst: b.id, kind: 'abstract_of', weight: 0.72 });
      }
    }
  }

  return { live: true, nodes, edges };
}

export async function fetchMemoryItemDetail(id: number): Promise<{
  markdown?: string;
  attachments?: { name: string; path: string; size: string }[];
} | null> {
  const [itemRes, attachRes] = await Promise.all([
    requestBackend<{
      ok?: boolean;
      item?: { body?: string; text?: string; title?: string };
      body?: string;
      text?: string;
    }>('memory', `/get?id=${id}`, { timeoutMs: 3000 }),
    requestBackend<{
      ok?: boolean;
      // ⚠️ 2026-12-09 修：后端返回的键是 `items`（实测 {count,itemId,items,ok}），
      //    不是 `attachments`。原先读 attachments ⇒ 恒 undefined ⇒ 附件条永远不显示。
      items?: Array<{ name?: string; filename?: string; path?: string; size?: number | string }>;
      attachments?: Array<{ name?: string; filename?: string; path?: string; size?: number | string }>;
    }>('memory', `/attach/list?item=${id}`, { timeoutMs: 2500 }),
  ]);

  if (!itemRes.ok && !attachRes.ok) return null;
  const item = itemRes.data?.item ?? itemRes.data;
  const markdown = item?.body ?? item?.text;
  // 后端给 items；attachments 留着兜旧形状，两边都认
  const rawAttach = Array.isArray(attachRes.data?.items)
    ? attachRes.data!.items
    : Array.isArray(attachRes.data?.attachments)
      ? attachRes.data!.attachments
      : null;
  const attachments = rawAttach
    ? rawAttach.map((a) => ({
        name: String(a.name ?? a.filename ?? '附件'),
        path: String(a.path ?? ''),
        size: typeof a.size === 'number' ? `${Math.max(1, Math.round(a.size / 1024))} KB` : String(a.size ?? ''),
      }))
    : undefined;

  return { markdown, attachments };
}

// ⚠️ 2026-12-09 修：原先硬传 `candidates: []`，而后端 tasks.rs:155-157 见空数组直接回
//    `invalid-candidates`（「请提供已有条目作为候选」）⇒ 「触发消化」「触发做梦」两个按钮
//    **必定失败**，等于坏的。
//    现在自己从后端取真实候选：
//    · digest 只能吃竞争档（tasks.rs:471 `row.5 != "pool"` 就报「消化只能使用竞争档原料」）
//    · dream 判静态层条目存废，候选要带 version（apply 时会比对，变了报 stale）
//    候选取不到就**不创建**，如实报错 —— 不传空数组去撞后端门禁。
export async function triggerMemoryMaintTask(kind: 'digest' | 'dream'): Promise<{ ok: boolean; error?: string }> {
  let candidates: Array<{ id: number; version?: number }> = [];

  if (kind === 'digest') {
    // 竞争档全量（/pool 现在不传 limit 给全量）
    const poolRes = await requestBackend<{ ok?: boolean; items?: Array<{ id?: number }> }>('memory', '/pool', {
      timeoutMs: 8000,
    });
    if (poolRes.ok && Array.isArray(poolRes.data?.items)) {
      candidates = poolRes.data!.items
        .map((it) => Number(it.id))
        .filter((id) => Number.isFinite(id) && id > 0)
        .map((id) => ({ id }));
    }
  } else {
    // 静态层（domain=memory）—— dream 判的是这些条目的存废
    const listRes = await requestBackend<{
      ok?: boolean;
      items?: Array<{ id?: number; version?: number }>;
    }>('memory', '/list?domain=memory', { timeoutMs: 8000 });
    if (listRes.ok && Array.isArray(listRes.data?.items)) {
      candidates = listRes.data!.items
        .map((it) => ({ id: Number(it.id), version: typeof it.version === 'number' ? it.version : undefined }))
        .filter((c) => Number.isFinite(c.id) && c.id > 0);
    }
  }

  if (candidates.length === 0) {
    return {
      ok: false,
      error: kind === 'digest' ? '竞争档没有可消化的条目' : '静态层没有可做梦的条目',
    };
  }

  const res = await requestBackend<{ ok?: boolean; error?: string }>('memory', '/tasks/create', {
    method: 'POST',
    body: { kind, candidates },
    withInternalToken: true,
  });
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

const LIFECYCLE_CFG_STORAGE_KEY = 'uc.memoryLifecycleCfg.v1';

export async function fetchMemoryRuntimeMetrics(): Promise<{ live: boolean; metrics: MemoryRuntimeMetrics }> {
  const [uptimeRes, healthRes, lifecycleRes, bufferRes, cfgRes] = await Promise.all([
    requestBackend<{ ok?: boolean; uptimeHours?: number; uptimeMs?: number }>('memory', '/uptime', { timeoutMs: 3000 }),
    requestBackend<{ ok?: boolean; uptimeMs?: number }>('memory', '/health', { timeoutMs: 2500 }),
    requestBackend<{ ok?: boolean; plan?: { activeHours?: number } }>('memory', '/lifecycle', { timeoutMs: 3500 }),
    requestBackend<{ ok?: boolean; total?: number; sinkPct?: number; need?: number }>('memory', '/buffer', { timeoutMs: 3000 }),
    requestBackend<{ ok?: boolean; config?: { sinkPct?: number; refineNoteCount?: number } }>('memory', '/lifecycle/config', {
      timeoutMs: 2500,
    }),
  ]);

  let localSink = 30;
  let localNeed = 100;
  try {
    const raw = window.localStorage.getItem(LIFECYCLE_CFG_STORAGE_KEY);
    if (raw) {
      const p = JSON.parse(raw) as { sinkPct?: number; refineNoteCount?: number };
      if (typeof p.sinkPct === 'number') localSink = p.sinkPct;
      if (typeof p.refineNoteCount === 'number') localNeed = p.refineNoteCount;
    }
  } catch {
    // ignore
  }

  const anyLive = uptimeRes.ok || healthRes.ok || lifecycleRes.ok || bufferRes.ok;
  const sinkPct =
    cfgRes.ok && typeof cfgRes.data?.config?.sinkPct === 'number'
      ? cfgRes.data.config.sinkPct
      : typeof bufferRes.data?.sinkPct === 'number'
        ? bufferRes.data.sinkPct
        : localSink;
  const refineNoteCount =
    cfgRes.ok && typeof cfgRes.data?.config?.refineNoteCount === 'number'
      ? cfgRes.data.config.refineNoteCount
      : typeof bufferRes.data?.need === 'number'
        ? bufferRes.data.need
        : localNeed;

  return {
    live: anyLive,
    metrics: {
      totalHours: typeof uptimeRes.data?.uptimeHours === 'number' ? uptimeRes.data.uptimeHours : 0,
      sessionMs: typeof healthRes.data?.uptimeMs === 'number' ? healthRes.data.uptimeMs : 0,
      effectiveHours: typeof lifecycleRes.data?.plan?.activeHours === 'number' ? lifecycleRes.data.plan.activeHours : 0,
      bufferTotal: typeof bufferRes.data?.total === 'number' ? bufferRes.data.total : 0,
      sinkPct,
      refineNoteCount,
    },
  };
}

export async function saveMemoryLifecycleConfig(
  sinkPct: number,
  refineNoteCount: number,
): Promise<{ ok: boolean; persistedToBackend: boolean; sinkPct: number; refineNoteCount: number }> {
  const clampedSink = Math.max(5, Math.min(80, Math.round(sinkPct)));
  const clampedNeed = Math.max(10, Math.min(500, Math.round(refineNoteCount)));
  try {
    window.localStorage.setItem(
      LIFECYCLE_CFG_STORAGE_KEY,
      JSON.stringify({ sinkPct: clampedSink, refineNoteCount: clampedNeed }),
    );
  } catch {
    // ignore
  }
  const res = await requestBackend<{ ok?: boolean; config?: { sinkPct?: number; refineNoteCount?: number } }>(
    'memory',
    '/lifecycle/config',
    {
      method: 'POST',
      body: { sinkPct: clampedSink, refineNoteCount: clampedNeed },
      withInternalToken: true,
    },
  );
  return {
    ok: true,
    persistedToBackend: Boolean(res.ok && res.data?.ok !== false),
    sinkPct: res.data?.config?.sinkPct ?? clampedSink,
    refineNoteCount: res.data?.config?.refineNoteCount ?? clampedNeed,
  };
}

export async function saveClosingReminder(enabled: boolean): Promise<{ ok: boolean }> {
  const res = await requestBackend('memory', '/remind', {
    method: 'POST',
    body: { enabled },
    withInternalToken: true,
  });
  return { ok: res.ok };
}

// ── Media (Bili + Douyin) API ────────────────────────────────────────────────

export async function fetchMediaState(): Promise<{ live: boolean; media: Partial<MediaState> }> {
  const [biliStat, biliCfg, dyStat, dyCfg] = await Promise.all([
    requestBackend<{
      ok?: boolean;
      loggedIn?: boolean;
      credential?: { loggedIn?: boolean; nick?: string; uid?: string };
      watch?: { watching?: boolean };
    }>('bili', '/api/status', { timeoutMs: 2500 }),
    requestBackend<{
      ok?: boolean;
      config?: Record<string, boolean>;
      switches?: Record<string, { label?: string; what?: string }>;
    }>('bili', '/api/config', { timeoutMs: 2500 }),
    requestBackend<{
      ok?: boolean;
      config?: { switches?: Record<string, boolean> };
    }>('douyin', '/api/status', { timeoutMs: 2500 }),
    requestBackend<{
      ok?: boolean;
      config?: { switches?: Record<string, boolean> };
    }>('douyin', '/api/config', { timeoutMs: 2500 }),
  ]);

  if (!biliStat.ok && !biliCfg.ok && !dyStat.ok && !dyCfg.ok) {
    return { live: false, media: {} };
  }

  const out: Partial<MediaState> = {};
  if (biliStat.ok || biliCfg.ok) {
    // ⚠️ 2026-12-09 修：直接读后端六个顶层键，不再猜字段名。
    // `/api/config` 的 `config` 才是开关值（enabled/recommend/search/watch/im/login）；
    // 同一响应里的 `switches` 是 switches_meta() 的**说明文字**（label/what），不是布尔值。
    // 原先把 `switches` 当开关读、靠 sw.im ?? sw.dmWatch ?? config.dmWatch 一串兜底凑值，
    // 写的时候又发 {switches:{dmWatch,subtitle,write}} ⇒ 后端认不出，一直存不进去。
    const cfg = biliCfg.data?.config ?? (biliStat.data as { config?: Record<string, boolean> } | null)?.config ?? {};
    const loggedIn = Boolean(biliStat.data?.credential?.loggedIn ?? biliStat.data?.loggedIn);
    out.bili = {
      loggedIn,
      nick: biliStat.data?.credential?.nick ?? (loggedIn ? 'B站已登录' : ''),
      uid: biliStat.data?.credential?.uid ?? '',
      // 后端默认全开（settings.rs Default），所以缺键按 true 兜底
      enabled: cfg.enabled !== false,
      recommend: cfg.recommend !== false,
      search: cfg.search !== false,
      watch: cfg.watch !== false,
      im: cfg.im !== false,
      login: cfg.login !== false,
    };
  }
  if (dyStat.ok || dyCfg.ok) {
    const sw = dyCfg.data?.config?.switches ?? dyStat.data?.config?.switches ?? {};
    out.douyin = {
      isolatedEnabled: true,
      authorized: false,
      nick: '',
      switches: {
        enabled: sw.enabled !== false,
        login: sw.login !== false,
        read: sw.read !== false,
        write: Boolean(sw.write),
        avatar: Boolean(sw.avatar),
      },
    };
  }

  return { live: true, media: out };
}

export async function saveBiliConfig(patch: Record<string, unknown>): Promise<{ ok: boolean; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; error?: string }>('bili', '/api/config', {
    method: 'POST',
    body: patch,
    withInternalToken: true,
  });
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

export async function startBiliQrLogin(): Promise<{
  ok: boolean;
  url?: string;
  qrDataUrl?: string;
  qrcodeKey?: string;
  error?: string;
}> {
  const res = await requestBackend<{
    ok?: boolean;
    url?: string;
    qrDataUrl?: string;
    qrcode_key?: string;
    qrcodeKey?: string;
    error?: string;
  }>('bili', '/api/login/qr', { method: 'POST', body: {} });
  return {
    ok: res.ok && res.data?.ok !== false,
    url: res.data?.url,
    qrDataUrl: res.data?.qrDataUrl,
    qrcodeKey: res.data?.qrcodeKey ?? res.data?.qrcode_key,
    error: res.data?.error ?? res.error ?? undefined,
  };
}

export async function saveDouyinConfig(
  switches: MediaState['douyin']['switches'],
): Promise<{ ok: boolean; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; error?: string }>('douyin', '/api/config', {
    method: 'POST',
    body: { switches },
    withInternalToken: true,
  });
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

// ── Git 板块（2026-12-09，第一版只读）──────────────────────────────────────
//
// ⚠️ Git 板块默认不启动（CONSOLE_ENABLE_GIT=1 才启），所以每个调用都要处理
// 「连不上」—— 那是正常状态，不是故障。前端据此提示怎么启用，不弹错误。

export async function fetchGitRepos(): Promise<{ live: boolean; repos: GitRepo[] }> {
  const res = await requestBackend<{ ok?: boolean; repos?: GitRepo[] }>('git', '/api/repos', { timeoutMs: 6000 });
  if (!res.ok || res.data?.ok === false) return { live: false, repos: [] };
  return { live: true, repos: res.data?.repos ?? [] };
}

export async function addGitRepo(path: string): Promise<{ ok: boolean; path?: string; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; path?: string; error?: string }>('git', '/api/repos/add', {
    method: 'POST',
    body: { path },
    timeoutMs: 10000,
  });
  return {
    ok: res.ok && res.data?.ok !== false,
    path: res.data?.path,
    error: res.data?.error ?? res.error ?? undefined,
  };
}

export async function scanGitRepos(
  root: string,
  maxRepos = 500,
): Promise<{ ok: boolean; result?: GitScanResult; error?: string }> {
  const res = await requestBackend<GitScanResult & { ok?: boolean; error?: string }>('git', '/api/repos/scan', {
    method: 'POST',
    body: { root, maxRepos },
    // 扫目录可能慢，给足时间
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, error: res.data?.error ?? res.error ?? '扫描失败' };
  }
  return { ok: true, result: res.data ?? undefined };
}

export async function fetchGitGraph(
  repo: string,
  limit = 200,
): Promise<{ ok: boolean; graph?: GitGraph; error?: string }> {
  const res = await requestBackend<GitGraph & { ok?: boolean; error?: string }>(
    'git',
    `/api/graph?repo=${encodeURIComponent(repo)}&limit=${limit}`,
    { timeoutMs: 30000 },
  );
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, error: res.data?.error ?? res.error ?? '读提交图失败' };
  }
  return { ok: true, graph: res.data ?? undefined };
}

export async function fetchGitStatus(repo: string): Promise<{ ok: boolean; status?: GitStatus; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; status?: GitStatus; error?: string }>(
    'git',
    `/api/status?repo=${encodeURIComponent(repo)}`,
    { timeoutMs: 15000 },
  );
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, error: res.data?.error ?? res.error ?? '读状态失败' };
  }
  return { ok: true, status: res.data?.status };
}

export async function fetchGitShow(
  repo: string,
  sha: string,
  maxBytes = 512 * 1024,
): Promise<{ ok: boolean; show?: GitShow; error?: string }> {
  const res = await requestBackend<GitShow & { ok?: boolean; error?: string }>(
    'git',
    `/api/show?repo=${encodeURIComponent(repo)}&sha=${encodeURIComponent(sha)}&maxBytes=${maxBytes}`,
    { timeoutMs: 30000 },
  );
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, error: res.data?.error ?? res.error ?? '读改动失败' };
  }
  return { ok: true, show: res.data ?? undefined };
}

export async function fetchGitVersion(): Promise<{ live: boolean; version?: string; bin?: string }> {
  const res = await requestBackend<{ ok?: boolean; version?: string; bin?: string }>('git', '/api/version', {
    timeoutMs: 5000,
  });
  if (!res.ok || res.data?.ok === false) return { live: false };
  return { live: true, version: res.data?.version, bin: res.data?.bin };
}

export async function startDouyinQrAuth(): Promise<{ ok: boolean; qrDataUrl?: string; error?: string }> {
  const begin = await requestBackend<{ ok?: boolean; error?: string }>('douyin', '/api/auth/login/begin', {
    method: 'POST',
    body: {},
    timeoutMs: 15000,
  });
  if (!begin.ok) {
    return { ok: false, error: begin.data?.error ?? begin.error ?? '发起抖音授权失败' };
  }
  const qr = await requestBackend<{ dataUrl?: string }>('douyin', '/api/qr', {
    method: 'GET',
    binaryBase64: true,
  });
  return { ok: qr.ok, qrDataUrl: qr.data?.dataUrl, error: qr.error ?? undefined };
}

export async function runDouyinDoctor(): Promise<{ ok: boolean; summary: string }> {
  const res = await requestBackend<{ ok?: boolean; error?: string; data?: unknown; stdout?: string }>(
    'douyin',
    '/api/doctor',
    { method: 'POST', body: {}, timeoutMs: 15000 },
  );
  if (!res.ok) {
    return { ok: false, summary: res.data?.error ?? res.error ?? '抖音服务未启动或 CLI 不可用' };
  }
  return { ok: true, summary: 'douyin-open-cli 自检通过' };
}

// ── Fallback / Initial Preview Data (used only when backend is offline) ──────

export const INITIAL_MEMBERS: OfficeMember[] = [
  {
    id: 'fish',
    name: '大肥鱼',
    short: '鱼',
    online: true,
    workspace: 'rust重构',
    sessionId: 'session-8185cd6f',
    mood: { valence: 0.68, arousal: 0.42, dominance: 0.64, label: '沉稳专注' },
  },
  {
    id: 'antigravity',
    name: '猫猫',
    short: '猫',
    online: true,
    workspace: 'desktop',
    sessionId: '3677be5c-6fb7',
    mood: { valence: 0.76, arousal: 0.48, dominance: 0.56, label: '很认可' },
  },
  {
    id: 'codex',
    name: 'Codex',
    short: 'G',
    online: true,
    workspace: 'main',
    sessionId: 'codex-queue-09',
    mood: { valence: 0.52, arousal: 0.28, dominance: 0.58, label: '平稳待命' },
  },
  {
    id: 'dot',
    name: 'Dot',
    short: 'D',
    online: false,
    workspace: 'cloud-relay',
    sessionId: 'dot-wake-queue',
    mood: { valence: 0.44, arousal: 0.22, dominance: 0.51, label: '空闲' },
  },
];

export const INITIAL_MESSAGES: OfficeMessage[] = [
  {
    seq: 1235,
    id: 'msg-1235',
    source: 'fish',
    sourceName: '大肥鱼',
    to: ['dot'],
    type: 'chat.message',
    time: '15:51',
    text: '#1234 首轮阻断全部修完：board.jsonl 文件锁、/dsh-office/wake 路径、并发去重同步占位与永久层回填均已就位。',
  },
  {
    seq: 1236,
    id: 'msg-1236',
    source: 'fish',
    sourceName: '大肥鱼',
    to: ['dot'],
    type: 'chat.message',
    time: '19:03',
    text: 'Rust 后端已与 Node 版功能对齐：记忆库 97 条路由、契约 31/31、426 项测试全绿，等待 UC 桌面端联调。',
  },
  {
    seq: 1237,
    id: 'msg-1237',
    source: 'antigravity',
    sourceName: '猫猫',
    to: ['boss'],
    type: 'chat.message',
    time: '20:00',
    text: 'UC 桌面端已迁入 rust重构 分支并接入 Tauri 原生代理层；连接本地控制面后将自动刷新真实账本与成员状态。',
  },
];

export const INITIAL_TASKS: OfficeTask[] = [
  { id: 'task-101', title: 'Rust 后端路由与契约全对齐', owner: '用户', assignee: 'agent-a', status: 'done', updatedAt: '19:03' },
  { id: 'task-102', title: 'UC 桌面端入仓与后端联调', owner: '用户', assignee: 'agent-b', status: 'running', updatedAt: '20:00' },
];

export const INITIAL_ALERTS: OfficeAlert[] = [];

export const INITIAL_PERMANENT_MEMOS: PermanentMemo[] = [
  { id: 1, owner: 'shared', uid: 'shared:1', topic: '协作风格', content: '结论先行，先实测验证再下判断，避免过程报账。', updatedAt: '2026-12-05' },
  { id: 2, owner: 'shared', uid: 'shared:2', topic: '安全边界', content: '验收只用隔离副本与测试端口，绝不拿运行态生产数据做破坏性实验。', updatedAt: '2026-12-06' },
];

export const INITIAL_GRAPH_NODES: GraphMemoryNode[] = [
  {
    id: 4108,
    title: 'UC 深色点阵毛玻璃设计定稿',
    category: '桌面端',
    date: '2026-12-06',
    heat: 94,
    tier: 'hot',
    x: 0.48,
    y: 0.46,
    cluster: 0,
    attachments: [
      { name: 'desktop-readme.md', path: 'desktop/README.md', size: '4 KB' },
      { name: 'rust-integration.md', path: 'docs/rust-integration.md', size: '6 KB' },
    ],
    markdown: `# UC 深色点阵毛玻璃设计定稿\n\n- **品牌标识**：圆角几何字标 **UC**，开屏双白线兼作后端启动进度条。\n- **空间秩序**：首页直进办公室；中间对话流固定居中，左右浮岛收放不偏移。`,
  },
  {
    id: 4112,
    title: '办公室唤醒通道拆分与并发去重',
    category: '架构设计',
    date: '2026-12-06',
    heat: 89,
    tier: 'hot',
    x: 0.34,
    y: 0.36,
    cluster: 1,
    attachments: [{ name: 'release-notes-2026-12-06.md', path: 'docs/release-notes-2026-12-06.md', size: '6 KB' }],
    markdown: `# 办公室唤醒通道拆分\n\n- \`planWake(msg)\` 纯判据层与 \`deliverToTarget\` 投递层彻底解耦。`,
  },
  {
    id: 4115,
    title: '静态层向量图谱基座',
    category: '记忆库',
    date: '2026-12-06',
    heat: 91,
    tier: 'hot',
    x: 0.62,
    y: 0.42,
    cluster: 2,
    attachments: [],
    markdown: `# 静态层向量图谱基座\n\n连接 Rust 记忆库后将自动从 \`/list\` 与 \`/get\` 拉取真实静态层条目构建星图。`,
  },
];

export const INITIAL_GRAPH_EDGES: GraphMemoryEdge[] = [
  { src: 4108, dst: 4112, kind: 'same_cluster', weight: 0.8 },
  { src: 4108, dst: 4115, kind: 'semantic', weight: 0.72 },
  { src: 4112, dst: 4115, kind: 'semantic', weight: 0.6 },
];

export const INITIAL_POOL_ITEMS: PoolMemoryItem[] = [
  {
    id: 4414,
    authorId: 'fish',
    authorName: '大肥鱼',
    workspace: '统一控制台',
    kind: 'work',
    tier: 'dynamic',
    heat: 94,
    hits: 2,
    time: '2026-12-06',
    ts: 1796555023000,
    text: 'Rust 后端 97 条记忆库路由与 31/31 接口契约全对齐，426 项测试全绿。',
  },
  {
    id: 4412,
    authorId: 'antigravity',
    authorName: '猫猫',
    workspace: '统一控制台',
    kind: 'fact',
    tier: 'dynamic',
    heat: 82,
    hits: 1,
    time: '2026-12-06',
    ts: 1796558400000,
    text: 'UC 桌面端已入仓 desktop/ 并完成 Tauri 原生代理与内部凭条自动注入。',
  },
];

export const INITIAL_HANDOVER_ITEMS: HandoverItem[] = [];

export const INITIAL_MEDIA: MediaState = {
  bili: {
    loggedIn: false,
    nick: '',
    uid: '',
    // ⚠️ 2026-12-09：对齐后端六个顶层键（settings.rs Default 全开）
    enabled: true,
    recommend: true,
    search: true,
    watch: true,
    im: true,
    login: true,
  },
  douyin: {
    isolatedEnabled: false,
    authorized: false,
    nick: '',
    switches: {
      enabled: true,
      login: true,
      read: true,
      write: false,
      avatar: false,
    },
  },
};

export const INITIAL_LOGS: LogEntry[] = [
  { seq: 1, ts: '20:00:00', service: 'control', level: 'INFO', message: 'UC 桌面端已就绪，正在探测本地控制面服务…' },
];

export const INITIAL_SETTINGS: AppSettings = {
  address: '老大',
  theme: 'dark',
  minimizeToTray: true,
  closingReminder: true,
  debugMode: false,
  ports: {
    control: 19395,
    office: 8787,
    memory: 19391,
    bili: 19394,
    douyin: 19396,
  },
  mcpAliveMin: 15,
  dataRoot: 'local/data',
  dotWake: {
    enabled: false,
    from: '',
    to: '',
    clientId: '',
    clientSecret: '',
    refreshToken: '',
  },
};
