import type {
  AgentWorkspaceGroup,
  AppSettings,
  DotWakeSettings,
  ExtensionSummary,
  LogEntry,
  MemberProfileMap,
  OfficeAlert,
  OfficeImageAttachment,
  OfficeMember,
  OfficeMessage,
  OfficeTask,
  ServiceId,
  ServiceStatusItem,
} from './types';
import { cleanDotWakeTargets, compatDotWakeTo, normalizeDotWakeRead, type RawDotWakeConfig } from './dotWakeTargets.ts';

// ── Tauri IPC helpers ────────────────────────────────────────────────────────

import { getTauriInvoke, requestBackend, getInstanceConfig } from './clientTransport';
import type { WorkspacePaths, ProxyResponse, ShellResult } from './clientTransport';
import { getTauriEventListen } from '../utils/tauriGlobal';
export * from './clientTransport';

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
  /** 媒体模块（console-media）是否在跑；可选能力 */
  mediaReady?: boolean;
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
    const raw = await invoke<RawDotWakeConfig>('read_dot_wake_config');
    // 解析规则（含 M1：targets 字段存在时不得用旧 to 复活已删目标）在 dotWakeTargets.ts 一处，可单测。
    return normalizeDotWakeRead(raw) as DotWakeSettings;
  } catch {
    return null;
  }
}

export async function writeDotWakeConfig(payload: DotWakeSettings): Promise<boolean> {
  const invoke = getTauriInvoke();
  if (!invoke) return false;
  try {
    // ⚠️ 2026-12-17 L1/M1：目标归一化/过滤规则统一在 dotWakeTargets.ts 一处（与 UI 校验共用）。
    const cleanTargets = cleanDotWakeTargets(payload.targets);
    const cleanPayload = {
      enabled: payload.enabled,
      from: payload.from.trim(),
      // M1：兼容旧顶层 `to` 只在有实际目标时写，删光目标时为空串，绝不回退旧 payload.to。
      to: compatDotWakeTo(cleanTargets),
      clientId: payload.clientId.trim(),
      clientSecret: payload.clientSecret.trim(),
      refreshToken: payload.refreshToken.trim(),
      targets: cleanTargets,
      ...(payload.proxy !== undefined ? { proxy: payload.proxy.trim() } : {}),
    };
    await invoke('write_dot_wake_config', { payload: cleanPayload });
    // 不原地修改调用方传入的 payload 对象（M6-P3-2）。
    void cleanPayload.to;
    void cleanTargets;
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

/**
 * 用系统默认浏览器打开链接（GitHub 设备授权页用）。
 *
 * ⚠️ 不能拿 `openExternalPath` 顶：那个会把相对路径拼到工作区下面，
 *    传 URL 进来会拼成 `工作区\https:\...`。Rust 侧只放行 http/https。
 */
export async function openExternalUrl(url: string): Promise<boolean> {
  const invoke = getTauriInvoke();
  if (!invoke) return false;
  try {
    await invoke('open_external_url', { url });
    return true;
  } catch {
    return false;
  }
}

/**
 * 弹系统原生的文件夹选择器，返回选中的绝对路径；取消返回 null。
 *
 * ⚠️ 走的是 Tauri 官方 dialog 插件的 `plugin:dialog|open`（Rust 侧注册在 lib.rs，
 *    权限只放行 `dialog:allow-open`）。项目**没有**装 `@tauri-apps/plugin-dialog`
 *    这个 npm 包，所以 `dialog plugin frontend API` 不存在，只能直接 invoke 命令名。
 *
 * ⚠️ 返回值形状：桌面端是 `Folder(Option<FilePath>)`，`FilePath` 是 untagged 的
 *    Path/Url —— Windows 上就是普通字符串路径；移动端可能是 URL 对象。
 *    这里只认字符串，其余一律当取消（不猜、不硬转）。
 *
 * 选不上（没在 Tauri 里跑、权限没放行、插件没注册）会抛错，调用方自己决定怎么提示。
 */
export async function pickFolder(title = '选择文件夹'): Promise<string | null> {
  const invoke = getTauriInvoke();
  if (!invoke) throw new Error('当前不是桌面端环境，没有原生文件夹选择器');
  const res = await invoke<unknown>('plugin:dialog|open', {
    options: { directory: true, multiple: false, title },
  });
  return typeof res === 'string' && res.trim() ? res : null;
}

export async function pickReleaseAssets(): Promise<string[]> {
  const invoke = getTauriInvoke();
  if (!invoke) throw new Error('请在 UC 桌面端选择附件');
  const picked = await invoke<unknown>('plugin:dialog|open', {
    options: { directory: false, multiple: true, title: '选择发布附件' },
  });
  return Array.isArray(picked) ? picked.filter((path): path is string => typeof path === 'string' && !!path.trim()) : [];
}

export interface GitHubReleasePreview {
  owner: string;
  name: string;
  login: string;
  tag: string;
  title: string;
  notes: string;
  assets: string[];
}

export async function fetchGitHubReleaseTags(owner: string, name: string) {
  const query = new URLSearchParams({ owner, name });
  const res = await requestBackend<{ ok?: boolean; tags?: string[] }>('git', `/api/github/repo/release-tags?${query}`);
  if (!res.ok || res.data?.ok === false) return { ok: false as const, ...gitError(res) };
  return { ok: true as const, tags: res.data?.tags ?? [] };
}

export async function fetchGitHubRelease(owner: string, name: string, tag: string) {
  const query = new URLSearchParams({ owner, name, tag });
  const res = await requestBackend<{ ok?: boolean; url?: string; isDraft?: boolean }>('git', `/api/github/repo/release?${query}`);
  if (!res.ok || res.data?.ok === false) return { ok: false as const, ...gitError(res) };
  return { ok: true as const, url: res.data?.isDraft ? undefined : res.data?.url };
}

export async function publishGitHubRelease(preview: GitHubReleasePreview) {
  const res = await requestBackend<{ ok?: boolean; url?: string }>('git', '/api/github/repo/release', {
    method: 'POST', body: { ...preview, confirm: true }, withInternalToken: true, timeoutMs: 270000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false as const, ...gitError(res) };
  return { ok: true as const, url: res.data?.url };
}

const PROFILES_STORAGE_KEY = 'uc.memberProfiles.v1';
const MAX_IMAGE_DATA_URL_CACHE = 64;
const imageDataUrlCache = new Map<string, string>();
function setImageDataUrlCache(key: string, value: string): void {
  if (imageDataUrlCache.has(key)) imageDataUrlCache.delete(key);
  imageDataUrlCache.set(key, value);
  while (imageDataUrlCache.size > MAX_IMAGE_DATA_URL_CACHE) {
    const oldest = imageDataUrlCache.keys().next().value;
    if (oldest === undefined) break;
    imageDataUrlCache.delete(oldest);
  }
}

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
  const invoke = getTauriInvoke();
  if (invoke) {
    try {
      await invoke('write_member_profiles', { payload: profiles });
    } catch {
      return false;
    }
  }
  try {
    window.localStorage.setItem(PROFILES_STORAGE_KEY, JSON.stringify(profiles));
  } catch {
    // ignore storage quota errors
  }
  return true;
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
      if (res && res.ok === false) {
        return { ok: false, dataUrl };
      }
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
        setImageDataUrlCache(saved.path, dataUrl);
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
    if (dataUrl) setImageDataUrlCache(path, dataUrl);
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
  const fmtLocal = (d: Date) =>
    `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
  if (typeof raw === 'number') {
    const d = new Date(raw > 1e12 ? raw : raw * 1000);
    if (!Number.isNaN(d.getTime())) return fmtLocal(d);
  }
  const s = String(raw).trim();
  // 20261206190343 -> 统一经本地 Date 解析后输出 HH:mm
  if (/^\d{14}$/.test(s)) {
    const d = new Date(
      Number(s.slice(0, 4)),
      Number(s.slice(4, 6)) - 1,
      Number(s.slice(6, 8)),
      Number(s.slice(8, 10)),
      Number(s.slice(10, 12)),
      Number(s.slice(12, 14)),
    );
    if (!Number.isNaN(d.getTime())) return fmtLocal(d);
    return `${s.slice(8, 10)}:${s.slice(10, 12)}`;
  }
  // ISO timestamp -> 本地 HH:mm
  if (s.includes('T') && s.length >= 16) {
    const d = new Date(s);
    if (!Number.isNaN(d.getTime())) return fmtLocal(d);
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
  extensions: ExtensionSummary[];
}

export async function probeBackendServices(): Promise<BootProbeResult> {
  const cfg = await getInstanceConfig();
  const ports = {
    control: cfg?.controlPort ?? 19395,
    office: cfg?.officePort ?? 8787,
    memory: cfg?.memoryPort ?? 19411,
    media: cfg?.mediaPort ?? 19394,
    git: cfg?.gitPort ?? 19398,
  };

  const res = await requestBackend<Record<string, unknown>>('control', '/status', { timeoutMs: 2500 });
  if (res.ok && res.data) {
    const rawServices = (res.data.services ?? {}) as Record<
      string,
      { phase?: string; port?: number; pid?: number | null; backendPid?: number | null; startedAt?: string | null; enabled?: boolean }
    >;
    const rawExt = (res.data.extensions ?? {}) as { items?: Array<Record<string, unknown>> };
    const extensions: ExtensionSummary[] = Array.isArray(rawExt.items)
      ? rawExt.items
          .filter((item) => typeof item.id === 'string' && item.installed !== false)
          .map((item) => ({
            id: String(item.id),
            name: typeof item.name === 'string' && item.name.trim() ? item.name.trim() : String(item.id),
            installed: item.installed !== false,
            running: Boolean(item.running),
            port: typeof item.port === 'number' ? item.port : 19390,
            defaultPort: typeof item.defaultPort === 'number' ? item.defaultPort : undefined,
            workspacePath: typeof item.workspacePath === 'string' ? item.workspacePath : undefined,
            lanAddress: typeof item.lanAddress === 'string' ? item.lanAddress : null,
            lanEnabled: typeof item.lanEnabled === 'boolean' ? item.lanEnabled : undefined,
          }))
      : [];
    const mapPhase = (p?: string): ServiceStatusItem['phase'] => {
      if (p === 'ready' || p === 'running') return 'ready';
      if (p === 'starting') return 'starting';
      if (p === 'error' || p === 'crashed' || p === 'failed') return 'error';
      return 'stopped';
    };
    const services: ServiceStatusItem[] = [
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
        backendPid: rawServices.memory?.backendPid,
        startedAt: rawServices.memory?.startedAt,
      },
      {
        id: 'media',
        label: '媒体账号',
        phase: mapPhase(rawServices.media?.phase),
        port: rawServices.media?.port ?? ports.media,
        pid: rawServices.media?.pid,
        enabled: rawServices.media?.enabled ?? mapPhase(rawServices.media?.phase) === 'ready',
      },
      {
        id: 'git',
        label: 'Git',
        phase: mapPhase(rawServices.git?.phase),
        port: rawServices.git?.port ?? ports.git,
        pid: rawServices.git?.pid,
      },
    ];
    const vrGarden = extensions.find((e) => e.id === 'vr-garden');
    if (vrGarden) {
      services.push({
        id: 'vr-garden',
        label: 'VR 花园',
        phase: vrGarden.running ? 'ready' : 'stopped',
        port: vrGarden.port,
        enabled: vrGarden.running,
        isExtension: true,
      });
    }
    return {
      live: true,
      instanceId: typeof res.data.instanceId === 'string' ? res.data.instanceId : undefined,
      dataRoot: typeof res.data.dataRoot === 'string' ? res.data.dataRoot : undefined,
      services,
      extensions,
    };
  }

  return {
    live: false,
    extensions: [],
    services: [
      { id: 'control', label: '控制面', phase: 'stopped', port: ports.control },
      { id: 'office', label: '办公室', phase: 'stopped', port: ports.office },
      { id: 'memory', label: '记忆库', phase: 'stopped', port: ports.memory },
      { id: 'media', label: '媒体账号', phase: 'stopped', port: ports.media },
      { id: 'git', label: 'Git', phase: 'stopped', port: ports.git },
    ],
  };
}

export async function ensureAllServices(): Promise<{ ok: boolean; error?: string }> {
  const res = await requestBackend('control', '/ensure', { method: 'POST', timeoutMs: 15000 });
  return { ok: res.ok, error: res.error ?? undefined };
}

export async function ensureDesktopServices(): Promise<{ ok: boolean; error?: string }> {
  const invoke = getTauriInvoke();
  if (!invoke) return ensureAllServices();
  try {
    await invoke('ensure_desktop_services');
    return { ok: true };
  } catch (e) {
    return { ok: false, error: String(e) };
  }
}

export async function stopAllServices(): Promise<{ ok: boolean; error?: string }> {
  const res = await requestBackend('control', '/stop', { method: 'POST', timeoutMs: 10000 });
  return { ok: res.ok, error: res.error ?? undefined };
}

export async function stopService(id: ServiceId): Promise<{ ok: boolean; error?: string }> {
  if (id === 'control') return { ok: false, error: '控制面不可单独关闭' };
  if (id === 'vr-garden') {
    const res = await requestBackend<{ ok?: boolean; error?: string }>('control', '/extensions/vr-garden/stop', {
      method: 'POST',
      timeoutMs: 15000,
      withInternalToken: true,
    });
    return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
  }
  const res = await requestBackend<{ ok?: boolean; error?: string }>('control', '/stop', {
    method: 'POST',
    body: { service: id },
    timeoutMs: 10000,
  });
  return {
    ok: res.ok && res.data?.ok !== false,
    error: res.data?.error ?? res.error ?? undefined,
  };
}

export async function restartService(id: ServiceId): Promise<{ ok: boolean; error?: string }> {
  if (id === 'control') return { ok: false, error: '控制面不可自我重启' };
  if (id === 'vr-garden') {
    const res = await requestBackend<{ ok?: boolean; error?: string }>('control', '/extensions/vr-garden/restart', {
      method: 'POST',
      timeoutMs: 20000,
      // 2026-12-15 评审 M1：supervisor 的扩展启停/重启接口现在要求 x-console-internal 凭条。
      withInternalToken: true,
    });
    return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
  }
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
    if (s === 'office' || s === 'memory' || s === 'media' || s === 'git' || s === 'control') return s;
    if (s === 'vr-garden' || s === 'extensions' || s === 'garden') return 'vr-garden';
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

export type WakePurpose = 'office' | 'garden' | 'media';

export interface BindingItem {
  agentId: string;
  purpose: string;
  sessionId: string;
  host?: string;
  workspace?: string;
  version?: number;
}

export async function fetchBindingsState(): Promise<{
  ok: boolean;
  bindings: BindingItem[];
  syncPurposes: Record<string, boolean>;
  error?: string;
}> {
  const res = await requestBackend<{
    bindings?: BindingItem[];
    syncPurposes?: Record<string, boolean>;
    error?: string;
  }>('control', '/bindings', { withInternalToken: true, timeoutMs: 2500 });
  if (!res.ok) {
    return { ok: false, bindings: [], syncPurposes: {}, error: res.data?.error || res.error || '读取绑定失败' };
  }
  return {
    ok: true,
    bindings: Array.isArray(res.data?.bindings) ? res.data!.bindings : [],
    syncPurposes: (res.data?.syncPurposes && typeof res.data.syncPurposes === 'object') ? res.data.syncPurposes : {},
  };
}

export async function setWakeSync(
  agentId: string,
  enabled: boolean,
): Promise<{ ok: boolean; enabled?: boolean; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; enabled?: boolean; error?: string }>('control', '/bindings/sync', {
    method: 'POST',
    body: { agentId, enabled },
    withInternalToken: true,
    timeoutMs: 2500,
  });
  return {
    ok: res.ok && res.data?.ok !== false,
    enabled: res.data?.enabled,
    error: res.data?.error ?? res.error ?? undefined,
  };
}

export async function setOfficeBinding(
  agentId: string,
  sessionId: string,
  workspace?: string,
  purpose: WakePurpose = 'office',
): Promise<{ ok: boolean; syncedPurposes?: string[]; error?: string }> {
  // 1. Register session first so newly picked host sessions are recognized by control plane
  const sRes = await requestBackend<{ ok?: boolean; error?: string }>('control', '/sessions', {
    method: 'POST',
    body: {
      agentId,
      sessionId,
      ...(workspace ? { workspace } : {}),
    },
    withInternalToken: true,
    timeoutMs: 3000,
  });
  if (!sRes.ok || sRes.data?.ok === false) {
    return { ok: false, error: sRes.data?.error || sRes.error || '注册会话失败' };
  }

  // 2. Read current binding expectedVersion for optimistic concurrency
  let expectedVersion = 0;
  const bRes = await requestBackend<{
    bindings?: Array<{ agentId?: string; purpose?: string; version?: number }>;
    error?: string;
  }>('control', '/bindings', { withInternalToken: true, timeoutMs: 2500 });
  if (!bRes.ok) {
    return { ok: false, error: bRes.data?.error || bRes.error || '读取当前绑定版本失败' };
  }
  if (Array.isArray(bRes.data?.bindings)) {
    const cur = bRes.data.bindings.find((b) => b.agentId === agentId && b.purpose === purpose);
    if (cur && typeof cur.version === 'number') expectedVersion = cur.version;
  }

  // 3. Bind session (supervisor automatically syncs office/garden/media when sync is enabled)
  const res = await requestBackend<{ ok?: boolean; syncedPurposes?: string[]; error?: string }>('control', '/bindings', {
    method: 'POST',
    body: {
      agentId,
      sessionId,
      purpose,
      ...(workspace ? { workspace } : {}),
      expectedVersion,
    },
    withInternalToken: true,
  });
  return {
    ok: res.ok && res.data?.ok !== false,
    syncedPurposes: res.data?.syncedPurposes,
    error: res.data?.error ?? res.error ?? undefined,
  };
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
        to: (() => {
          const rawTo: unknown = m.to;
          if (Array.isArray(rawTo)) {
            const arr = rawTo.map((x) => String(x).trim()).filter(Boolean);
            return arr.length > 0 ? arr : ['@all'];
          }
          if (typeof rawTo === 'string') {
            const arr = rawTo.split(',').map((x) => x.trim()).filter(Boolean);
            return arr.length > 0 ? arr : ['@all'];
          }
          return ['@all'];
        })(),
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

export async function fetchOfficeMembers(): Promise<{
  live: boolean;
  members: OfficeMember[];
  /** 控制面 /overview agents 原始证据（hosts / sessions / officeBinding），供成员卡按唤醒方式分组 */
  agentEvidence: Array<{
    id: string;
    hosts?: unknown;
    sessions?: number;
    officeBinding?: { sessionId?: string | null; purpose?: string } | null;
  }>;
  /** office /api/members 报告在线（online/alive）的成员 id（已小写规范化） */
  officeOnlineIds: string[];
}> {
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
        wakeMethods?: string[];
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
        wakeMethods?: string[];
        workspace?: string;
        cwd?: string;
      }> | Record<string, { name?: string; nick?: string; online?: boolean; alive?: boolean; busy?: boolean | string; wakeMethods?: string[]; workspace?: string }>;
    }>('office', '/api/members', { timeoutMs: 3000 }),
    requestBackend<{
      agents?: Array<{
        id: string;
        displayName?: string;
        nick?: string;
        hosts?: unknown;
        sessions?: number;
        officeBinding?: { sessionId?: string } | null;
      }>;
    }>('control', '/overview', { timeoutMs: 3000 }),
  ]);

  if (!memRes.ok && !ovRes.ok) {
    return { live: false, members: [], agentEvidence: [], officeOnlineIds: [] };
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

  const rawMap = new Map<string, { online: boolean; busy: boolean; wakeMethods?: string[]; workspace: string; name?: string }>();
  const rawDataObj = memRes.data?.data && !Array.isArray(memRes.data.data) && typeof memRes.data.data === 'object'
    ? (memRes.data.data as { members?: unknown })
    : null;
  const rawList = Array.isArray(memRes.data?.data)
    ? memRes.data!.data
    : Array.isArray(rawDataObj?.members)
      ? (rawDataObj!.members as Array<{
          id?: string;
          memberId?: string;
          name?: string | null;
          nick?: string | null;
          online?: boolean;
          alive?: boolean;
          assignable?: boolean;
          busy?: boolean | string;
          wakeMethods?: string[];
          workspace?: string;
          cwd?: string;
        }>)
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
        wakeMethods: Array.isArray(m.wakeMethods) ? m.wakeMethods.filter((x): x is string => typeof x === 'string') : undefined,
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
        wakeMethods: Array.isArray(m?.wakeMethods) ? m.wakeMethods.filter((x): x is string => typeof x === 'string') : undefined,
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

  const emptyMood = {
    valence: 0,
    arousal: 0,
    dominance: 0,
    // R2 archives legacy emotion data; there is no live emotion-state endpoint.
    label: 'R2 暂无实时情绪数据',
    empty: true,
  };

  const result: OfficeMember[] = dynamicIds.map((id) => {
    const liveInfo = rawMap.get(id);
    const resolvedName = liveInfo?.name || ovNames.get(id) || id;
    const sessionId = bindings.get(id) ?? '';
    return {
      id,
      name: resolvedName,
      short: resolvedName.slice(0, 1).toUpperCase() || id.slice(0, 1).toUpperCase(),
      online: liveInfo ? liveInfo.online : Boolean(sessionId),
      busy: liveInfo?.busy ?? false,
      wakeMethods: liveInfo?.wakeMethods,
      workspace: liveInfo?.workspace || (sessionId ? `已绑定 ${sessionId.slice(0, 8)}` : '未绑定'),
      sessionId,
      mood: emptyMood,
    };
  });

  // Sort online members first, then keep stable order
  result.sort((a, b) => Number(b.online) - Number(a.online));

  // 原始证据透传给调用方（唤醒方式分组只认这些运行时字段，不硬编码成员名）
  const agentEvidence = ovRes.ok && Array.isArray(ovRes.data?.agents)
    ? ovRes.data.agents
        .filter((a) => a && typeof a.id === 'string' && a.id)
        .map((a) => ({
          id: a.id,
          hosts: a.hosts,
          sessions: typeof a.sessions === 'number' ? a.sessions : 0,
          officeBinding: a.officeBinding ?? null,
        }))
    : [];
  const officeOnlineIds: string[] = [];
  for (const [id, info] of rawMap) if (info.online) officeOnlineIds.push(id.toLowerCase());

  return { live: true, members: result, agentEvidence, officeOnlineIds };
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
  // ⚠️ 2026-12-15 修：办公室 address 工具读写的是 `term` 字段（见 console-office bridge.rs
  //    的 "address" 分支：args.get("term") / data.term）。原来这里读 `address`、
  //    既读不到又存不进去 —— 设置页的称呼永远停在 INITIAL_SETTINGS 的「用户」。
  const res = await officeCall<{ term?: string }>('address', {}, 'boss');
  const addr = res.data?.data?.term ?? res.data?.term;
  return typeof addr === 'string' && addr.trim() ? addr.trim() : null;
}

export async function saveOfficeAddress(term: string): Promise<{ ok: boolean; error?: string }> {
  // ⚠️ 2026-12-15 修：传 `term`（后端 address 工具只认这个键；传 address 会被当成
  //    查询请求，不写盘）。
  const res = await officeCall('address', { term }, 'boss');
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

export async function setOfficeDebug(enabled: boolean): Promise<{ ok: boolean; error?: string }> {
  const res = await officeCall('set_debug', { enabled }, 'boss');
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

// ── Member passive recall (native R2 host settings) ─────────────────────
export type RecallHostSettings = Record<string, boolean>;

function validRecallSettings(response: unknown): RecallHostSettings | null {
  if (!response || typeof response !== 'object') return null;
  const { ok, members } = response as { ok?: unknown; members?: unknown };
  if (ok !== true || !members || typeof members !== 'object' || Array.isArray(members)) return null;
  if (!Object.values(members).every((v) => typeof v === 'boolean')) return null;
  return members as RecallHostSettings;
}

export async function fetchRecallHostSettings(): Promise<RecallHostSettings | null> {
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  try {
    return validRecallSettings(await invoke('memory_r2', { op: 'recallSettings', args: {} }));
  } catch {
    return null;
  }
}

export async function saveRecallHostSetting(memberId: string, enabled: boolean): Promise<{
  members: RecallHostSettings | null; error?: string;
}> {
  const invoke = getTauriInvoke();
  if (!invoke) return { members: null, error: '当前环境无法读取 UC 桌面召回设置' };
  try {
    const members = validRecallSettings(await invoke('memory_r2', {
      op: 'recallSettingSave', args: { memberId, enabled },
    }));
    if (!members || members[memberId] !== enabled) {
      return { members: null, error: '未收到召回设置保存后的确认' };
    }
    return { members };
  } catch (err) {
    return { members: null, error: String(err) };
  }
}

// ── Media (console-media 统一服务，P1) ─────────────────────────────────────────
// 桌面端 UI 通过 Tauri 后端转发到 console-media（内部凭条由桌面端补）；所有写操作都走后端裁决。

export type {
  MediaPlatformConfig, MediaPolicy, MediaPermissionPoint, MediaApproval, MediaInstanceInfo,
  MediaConfigResponse, MediaUnsupported, MediaResult,
} from './clientMediaTypes';
export { mediaUnsupported } from './clientMediaTypes';
export * from './clientMedia';

// ── Git 板块（2026-12-09，第一版只读）──────────────────────────────────────
//
// ⚠️ Git 板块默认不启动（CONSOLE_ENABLE_GIT=1 才启），所以每个调用都要处理
// 「连不上」—— 那是正常状态，不是故障。前端据此提示怎么启用，不弹错误。

import { gitError } from './clientGit';
export {
  fetchGitRepos,
  addGitRepo,
  createGitRepo,
  cloneGitRepo,
  scanGitRepos,
  fetchGitGraph,
  fetchGitStatus,
  fetchGitShow,
  fetchGitVersion,
  fetchGitFile,
  mergeGitIntoCommit,
  discardGitChanges,
  stashGitPush,
  stashGitPop,
  rollbackGitCommit,
  cherryPickCommit,
  fetchGitDiffBetween,
  fetchGitBranchUpstream,
  fetchGitBranchStatus,
  fetchGitMergeState,
  fetchGitAttribution,
  fetchGitDiff,
  commitGit,
  createGitTag,
  createGitBranch,
  checkoutGitBranch,
  previewGitMerge,
  mergeGit,
  resolveGitMerge,
  abortGitMerge,
  finishGitMerge,
  fetchGitRemote,
  pullGit,
  previewGitPush,
  pushGit,
  fetchGitHubStatus,
  startGitHubLogin,
  fetchGitHubLoginStatus,
  cancelGitHubLogin,
  logoutGitHub,
  fetchGitHubLinks,
  fetchGitHubRepos,
  searchGitHubRepos,
  fetchGitHubRepo,
  fetchGitHubRepoGraph,
  fetchGitHubRepoCommit,
  fetchGitHubPrs,
  fetchGitHubPr,
  fetchGitHubIssues,
  fetchGitHubIssue,
  setGitHubStar,
  fetchGitWorktrees,
  addGitWorktree,
  removeGitWorktree,
  forkGitHubRepo,
} from './clientGit';
export type { GitErrorCode, GitStagedCommitSnapshot } from './clientGit';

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

export const INITIAL_LOGS: LogEntry[] = [
  { seq: 1, ts: '20:00:00', service: 'control', level: 'INFO', message: 'UC 桌面端已就绪，正在探测本地控制面服务…' },
];

export async function setAudioReactive(enabled: boolean): Promise<boolean> {
  const invoke = getTauriInvoke();
  if (!invoke) return false;
  try {
    return await invoke<boolean>('set_audio_reactive', { enabled });
  } catch {
    return false;
  }
}

export async function getAudioSpectrum(): Promise<{
  active: boolean;
  level: number;
  bass: number;
  mid: number;
  high: number;
  bands: number[];
} | null> {
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  try {
    return await invoke('get_audio_spectrum');
  } catch {
    return null;
  }
}

export function listenAudioSpectrum(
  onFrame: (frame: { active: boolean; level: number; bass: number; mid: number; high: number; bands: number[] }) => void,
): () => void {
  let disposed = false;
  let unlisten: (() => void) | null = null;
  let pollId: number | null = null;

  const readLatest = () => {
    void getAudioSpectrum().then((frame) => {
      if (!disposed && frame) onFrame(frame);
    });
  };
  let lastEventAt = Number.NEGATIVE_INFINITY;
  const listen = getTauriEventListen();
  if (listen) {
    void listen<{ active: boolean; level: number; bass: number; mid: number; high: number; bands: number[] }>(
      'uc-audio-spectrum',
      (ev) => {
        if (!disposed && ev?.payload) {
          lastEventAt = performance.now();
          onFrame(ev.payload);
        }
      },
    )
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch(() => {
        if (disposed) return;
        if (pollId !== null) window.clearInterval(pollId);
        pollId = window.setInterval(readLatest, 33);
      });
    // Fill the gap if events are delayed or the WebView loses a subscription.
    // A hot stream still uses events, not ~30 IPC calls per second.
    pollId = window.setInterval(() => {
      if (performance.now() - lastEventAt > 350) readLatest();
    }, 120);
    readLatest();
  } else if (getTauriInvoke()) {
    pollId = window.setInterval(readLatest, 33);
    readLatest();
  }

  return () => {
    disposed = true;
    if (unlisten) {
      try {
        unlisten();
      } catch {
        // ignore unlisten error
      }
      unlisten = null;
    }
    if (pollId !== null) {
      window.clearInterval(pollId);
      pollId = null;
    }
  };
}

export const INITIAL_SETTINGS: AppSettings = {
  // 默认称呼是「用户」，不是任何称呼作者的口语词。
  // ⚠️ 2026-12-12：原来写死 '老大'，安装包发出去陌生人看到的是别人的叫法。
  //    用户自己在设置页改（或办公室成员卡里改）就覆盖这里；这只是一次性默认值。
  address: '用户',
  theme: 'dark',
  minimizeToTray: true,
  debugMode: false,
  ports: {
    control: 19395,
    office: 8787,
    memory: 19411,
    media: 19394,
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
    targets: [],
    proxy: '',
  },
};

// ── Office v2 API client（对齐 console-office/src/v2_http.rs）────────────────

export * from './clientOfficeV2';
export * from './officeSse';
