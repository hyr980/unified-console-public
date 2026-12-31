import type {
  AgentWorkspaceGroup,
  AppSettings,
  DbCleanupPayload,
  DbCleanupResponse,
  DbMaintenanceAction,
  DbMaintenanceResponse,
  DbOverviewResponse,
  DbSnapshotManifest,
  DbSnapshotsResponse,
  DotWakeSettings,
  EpisodicItem,
  EventAnchorItem,
  ExtensionSummary,
  GitAttribution,
  GitBranchCheckoutResult,
  GitBranchCreateResult,
  GitBranchStatus,
  GitCommitResult,
  GitDiff,
  GitFetchResult,
  GitFile,
  GitGraph,
  GitHubCommitDetail,
  GitHubIssue,
  GitHubLoginSession,
  GitHubPr,
  GitHubRemoteGraph,
  GitHubRemoteLink,
  GitHubRepo,
  GitHubSearchRepo,
  GitHubStatus,
  GitMergePreview,
  GitMergeResolveResult,
  GitMergeResult,
  GitMergeState,
  GitPullDiverged,
  GitPullResult,
  GitPushExpectation,
  GitPushResult,
  GitRepo,
  GitScanResult,
  GitShow,
  GitStatus,
  GitWorktree,
  GitWorktreeAddResult,
  GitWorktreeListResult,
  GitWorktreeRemoveResult,
  GraphMemoryEdge,
  GraphMemoryNode,
  HandoverItem,
  ItemHistoryListResponse,
  ItemHistoryRestoreResponse,
  LogEntry,
  MemberProfileMap,
  MemoryRuntimeMetrics,
  OfficeAlert,
  OfficeImageAttachment,
  OfficeMember,
  OfficeMessage,
  OfficeTask,
  OfficeV2ArchiveMessagesQuery,
  OfficeV2ArchiveMessagesResponse,
  OfficeV2DeliveriesResponse,
  OfficeV2Event,
  OfficeV2EventsTicketResponse,
  OfficeV2HandoverRequest,
  OfficeV2HandoverResponse,
  OfficeV2MarkReadRequest,
  OfficeV2MarkReadResponse,
  OfficeV2MemberResponse,
  OfficeV2MessageResponse,
  OfficeV2MessagesPageQuery,
  OfficeV2MessagesPageResponse,
  OfficeV2MemberKind,
  OfficeV2WakeMode,
  OfficeV2RegisterWorkspaceRequest,
  OfficeV2RegisterWorkspaceResponse,
  OfficeV2RoomMembersResponse,
  OfficeV2RoomsResponse,
  OfficeV2SendMessageRequest,
  OfficeV2SendMessageResponse,
  OfficeV2UpsertMemberRequest,
  OfficeV2WorkspacesResponse,
  PermanentMemo,
  PoolKind,
  PoolMemoryItem,
  RecentHistoryResponse,
  ServiceId,
  ServiceStatusItem,
  UnifiedRecallConfig,
  UnifiedRecallStatus,
} from './types';
import { cleanDotWakeTargets, compatDotWakeTo, normalizeDotWakeRead, type RawDotWakeConfig } from './dotWakeTargets.ts';

// ── Tauri IPC helpers ────────────────────────────────────────────────────────

interface TauriInvoke {
  <T = unknown>(cmd: string, args?: Record<string, unknown>): Promise<T>;
}

export function getTauriInvoke(): TauriInvoke | null {
  const w = window as unknown as {
    __TAURI__?: { core?: { invoke?: TauriInvoke } };
  };
  return w.__TAURI__?.core?.invoke ?? null;
}

export interface InstanceConfig {
  controlPort: number;
  officePort: number;
  memoryPort: number;
  /** 媒体模块单一服务（console-media）端口，默认 19394 */
  mediaPort?: number;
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
        // ⚠️ 2026-12-11 复审（H1）：console-git 的写接口要 `x-console-internal` 凭条
        // （服务绑 127.0.0.1，同机其他用户进程也连得进来，登记表挡不住它们）。
        // Git 业务读写一律带凭条；未建立内部凭条或凭条错误时后端拒绝。健康探测例外。
        // media 服务的所有接口（配置/审计/状态/P2/P3/P4）都要求内部凭条；git 同理。其余服务按需显式传。
        withInternalToken: opts?.withInternalToken ?? (service === 'git' || service === 'media'),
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
    const rec = data as Record<string, unknown> | null;
    const err = !res.ok
      ? ((typeof rec?.error === 'string' && rec.error) ||
          (typeof rec?.message === 'string' && rec.message) ||
          `HTTP ${res.status}`)
      : null;
    return { ok: res.ok, status: res.status, data, text, error: err };
  } catch (e) {
    return { ok: false, status: 0, data: null, text: null, error: String(e) };
  } finally {
    window.clearTimeout(timer);
  }
}

export async function requestExtension<T = Record<string, unknown>>(
  extensionId: string,
  path: string,
  opts?: {
    method?: 'GET' | 'POST' | 'DELETE' | 'PUT';
    body?: unknown;
    headers?: Record<string, string>;
    binaryBase64?: boolean;
    timeoutMs?: number;
  },
): Promise<ProxyResponse<T>> {
  const invoke = getTauriInvoke();
  if (invoke) {
    try {
      return await invoke<ProxyResponse<T>>('extension_request', {
        extensionId,
        method: opts?.method ?? 'GET',
        path,
        body: opts?.body ?? null,
        headers: opts?.headers ?? null,
        binaryBase64: opts?.binaryBase64 ?? false,
        timeoutMs: opts?.timeoutMs ?? 10000,
      });
    } catch (e) {
      return { ok: false, status: 0, data: null, text: null, error: String(e) };
    }
  }

  const controller = new AbortController();
  const timer = window.setTimeout(() => controller.abort(), opts?.timeoutMs ?? 8000);
  try {
    const normalizedPath = path.startsWith('/') ? path : `/${path}`;
    const res = await fetch(`/proxy/ext/${encodeURIComponent(extensionId)}${normalizedPath}`, {
      method: opts?.method ?? 'GET',
      headers: {
        ...(opts?.body ? { 'Content-Type': 'application/json' } : {}),
        ...(opts?.headers ?? {}),
      },
      body: opts?.body ? JSON.stringify(opts.body) : undefined,
      signal: controller.signal,
    });
    const text = await res.text();
    let data: T | null = null;
    try {
      data = JSON.parse(text) as T;
    } catch {
      data = null;
    }
    const payloadMsg = (data as { payload?: { message?: string }; error?: string } | null)?.payload?.message;
    const err = !res.ok
      ? payloadMsg || ((data as Record<string, unknown> | null)?.error as string | undefined) || `HTTP ${res.status}`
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
 *    这个 npm 包，所以 `window.__TAURI__.dialog` 不存在，只能直接 invoke 命令名。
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
    memory: cfg?.memoryPort ?? 19391,
    media: cfg?.mediaPort ?? 19394,
    git: cfg?.gitPort ?? 19398,
  };

  const res = await requestBackend<Record<string, unknown>>('control', '/status', { timeoutMs: 2500 });
  if (res.ok && res.data) {
    const rawServices = (res.data.services ?? {}) as Record<
      string,
      { phase?: string; port?: number; pid?: number | null; enabled?: boolean }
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
      wakeMethods: liveInfo?.wakeMethods,
      workspace: liveInfo?.workspace || (sessionId ? `已绑定 ${sessionId.slice(0, 8)}` : '未绑定'),
      sessionId,
      mood: emo ?? emptyMood,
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
      const hasHeatPct = typeof it.heatPct === 'number';
      const rawHeat = hasHeatPct ? it.heatPct! : typeof it.heat === 'number' ? it.heat : 50;
      // heatPct 恒为 0..100 百分数，不得把 0.5% 误放大为 50%；仅旧字段 heat 在 (0, 1] 时按比例换算
      const heat =
        !hasHeatPct && rawHeat <= 1 && rawHeat > 0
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

export async function fetchEventAnchors(opts?: {
  scope?: string;
  status?: string;
  workspace?: string;
  q?: string;
  limit?: number;
}): Promise<{ live: boolean; events: EventAnchorItem[]; total: number }> {
  const params = new URLSearchParams();
  if (opts?.scope && opts.scope !== 'all') params.set('scope', opts.scope);
  if (opts?.status && opts.status !== 'all') params.set('status', opts.status);
  if (opts?.workspace && opts.workspace !== 'all') params.set('workspace', opts.workspace);
  if (opts?.q?.trim()) params.set('q', opts.q.trim());
  if (typeof opts?.limit === 'number' && opts.limit > 0) params.set('limit', String(opts.limit));
  const qs = params.toString();
  const res = await requestBackend<{
    ok?: boolean;
    events?: EventAnchorItem[];
    total?: number;
  }>('memory', `/events${qs ? `?${qs}` : ''}`, {
    withInternalToken: true,
    timeoutMs: 5000,
  });
  if (!res.ok || res.data?.ok === false || !Array.isArray(res.data?.events)) {
    return { live: false, events: [], total: 0 };
  }
  const events = res.data.events;
  return {
    live: true,
    events,
    total: typeof res.data.total === 'number' ? res.data.total : events.length,
  };
}

export async function fetchEpisodicItems(opts?: {
  owner?: string;
  includeOthers?: boolean;
  visibility?: string;
  q?: string;
  limit?: number;
}): Promise<{ live: boolean; items: EpisodicItem[]; total: number }> {
  const params = new URLSearchParams();
  if (opts?.owner && opts.owner !== 'all') params.set('owner', opts.owner);
  if (opts?.includeOthers !== undefined) params.set('includeOthers', opts.includeOthers ? '1' : '0');
  if (opts?.visibility && opts.visibility !== 'all') params.set('visibility', opts.visibility);
  if (opts?.q?.trim()) params.set('q', opts.q.trim());
  if (typeof opts?.limit === 'number' && opts.limit > 0) params.set('limit', String(opts.limit));
  const qs = params.toString();
  const res = await requestBackend<{
    ok?: boolean;
    items?: EpisodicItem[];
    total?: number;
  }>('memory', `/episodic${qs ? `?${qs}` : ''}`, {
    withInternalToken: true,
    timeoutMs: 5000,
  });
  if (!res.ok || res.data?.ok === false || !Array.isArray(res.data?.items)) {
    return { live: false, items: [], total: 0 };
  }
  const items = res.data.items;
  return {
    live: true,
    items,
    total: typeof res.data.total === 'number' ? res.data.total : items.length,
  };
}

export type RecallHostSettings = Record<string, boolean>;

export async function fetchRecallHostSettings(): Promise<RecallHostSettings | null> {
  const res = await requestBackend<{ ok?: boolean; members?: RecallHostSettings }>(
    'memory', '/recall/unified/host-settings', { timeoutMs: 3000 },
  );
  return res.ok && res.data?.ok === true && res.data.members ? res.data.members : null;
}

export async function saveRecallHostSetting(memberId: string, enabled: boolean): Promise<{
  members: RecallHostSettings | null; error?: string;
}> {
  const res = await requestBackend<{ ok?: boolean; members?: RecallHostSettings; error?: string }>(
    'memory', '/recall/unified/host-settings',
    { method: 'POST', body: { memberId, enabled }, withInternalToken: true, timeoutMs: 5000 },
  );
  if (!res.ok || res.data?.ok !== true || !res.data.members) {
    return { members: null, error: res.data?.error ?? res.error ?? '保存失败' };
  }
  return { members: res.data.members };
}

export async function fetchUnifiedRecallStatus(): Promise<{
  live: boolean;
  status: UnifiedRecallStatus | null;
}> {
  const res = await requestBackend<{
    ok?: boolean;
    activeSessions?: number;
    config?: Partial<UnifiedRecallConfig>;
  }>('memory', '/recall/unified/status', { timeoutMs: 4000 });
  if (!res.ok || res.data?.ok === false || !res.data?.config) {
    return { live: false, status: null };
  }
  const c = res.data.config;
  return {
    live: true,
    status: {
      activeSessions: typeof res.data.activeSessions === 'number' ? res.data.activeSessions : 0,
      config: {
        enabled: Boolean(c.enabled),
        maxPasteChars: typeof c.maxPasteChars === 'number' ? c.maxPasteChars : 600,
        sessionStateTtlSec: typeof c.sessionStateTtlSec === 'number' ? c.sessionStateTtlSec : 7200,
        ultraRareDfRatio: typeof c.ultraRareDfRatio === 'number' ? c.ultraRareDfRatio : 0.006,
        ultraRareMinDf: typeof c.ultraRareMinDf === 'number' ? c.ultraRareMinDf : 5,
        workQuota: typeof c.workQuota === 'number' ? c.workQuota : 2,
        episodicQuota: typeof c.episodicQuota === 'number' ? c.episodicQuota : 1,
        tauEpisodic: typeof c.tauEpisodic === 'number' ? c.tauEpisodic : 0.66,
        tauStatic: typeof c.tauStatic === 'number' ? c.tauStatic : 0.68,
        tauPool: typeof c.tauPool === 'number' ? c.tauPool : 0.72,
        cooldownTurns: typeof c.cooldownTurns === 'number' ? c.cooldownTurns : 6,
        cooldownPenalty: typeof c.cooldownPenalty === 'number' ? c.cooldownPenalty : 0.2,
      },
    },
  };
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
    }>('memory', `/get?id=${id}`, { timeoutMs: 3000, withInternalToken: true }),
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

// ── Media (console-media 统一服务，P1) ─────────────────────────────────────────
// 桌面端 UI 通过 Tauri 后端转发到 console-media（内部凭条由桌面端补）；所有写操作都走后端裁决。

export interface MediaPlatformConfig {
  ownerUid?: string | null;
  /** 本人可绑定的多个稳定账号 ID（兼容旧单值 ownerUid；B 站 UID / 抖音号） */
  ownerUids?: string[];
  /** B 站投币独立开关与每日额度（-1=不限，0=不允许） */
  coinEnabled?: boolean;
  coinDailyLimit?: number;
  /** 互动策略等持久化键值正本（标量：布尔/数值/字符串） */
  interaction?: Record<string, boolean | number | string | null>;
  enabled: boolean;
  paused: boolean;
  dutyMember: string | null;
  members: Record<string, Partial<Record<MediaPermissionPoint, MediaPolicy>>>;
}

export type MediaPolicy = 'deny' | 'ask' | 'allow';
export type MediaPermissionPoint = 'public_browse' | 'private_content' | 'page_control' | 'interact' | 'send_message' | 'publish' | 'delete' | 'consume';

export interface MediaApproval {
  id: string;
  member: string;
  platform: string;
  action: string;
  summary: string;
  status: string;
  createdAt: number;
  decidedAt?: number | null;
}

export interface MediaInstanceInfo {
  alive: boolean;
  operator: string;
  leaseVersion: number;
  pageEpoch: number;
  account: string | null;
  accountConfirmed: boolean;
  zone: string;
  url: string;
}

export interface MediaConfigResponse {
  ok: boolean;
  version: number;
  platforms: Record<'bili' | 'douyin', MediaPlatformConfig>;
  duties?: Record<'bili' | 'douyin', { member: string | null; configured?: string; reason: string | null }>;
  approvals?: MediaApproval[];
  instances?: Record<string, MediaInstanceInfo>;
  desktopRegistered?: boolean;
  error?: string;
}

/** 后端未接通（404/501 或不可达）时返回统一标记，供页面优雅显示「未接通」而不假称成功。 */
export interface MediaUnsupported {
  ok: false;
  unsupported: true;
  code: string;
  error: string;
}
export type MediaResult<T> = T | MediaUnsupported;
export const mediaUnsupported = (error: string, code = 'not-wired'): MediaUnsupported => ({
  ok: false,
  unsupported: true,
  code,
  error,
});
function isUnsupported(res: { ok: boolean; status: number; error: string | null }): boolean {
  return !res.ok && (res.status === 404 || res.status === 501 || res.status === 405);
}

/** 确保媒体服务（console-media）已拉起。supervisor 默认不启动 media，经内部接口按需启用；幂等。 */
export async function ensureMediaService(): Promise<{ ok: boolean; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; enabled?: boolean; error?: string }>('control', '/media/service', {
    method: 'POST',
    body: { service: 'media', enabled: true },
    withInternalToken: true,
    timeoutMs: 20000,
  });
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

export async function fetchMediaConfig(): Promise<MediaConfigResponse | null> {
  const res = await requestBackend<MediaConfigResponse>('media', '/api/config', { timeoutMs: 6000 });
  if (!res.ok || !res.data) return null;
  return res.data;
}

export async function saveMediaConfig(patch: { platforms: Record<string, Record<string, unknown>> }): Promise<MediaConfigResponse> {
  const res = await requestBackend<MediaConfigResponse>('media', '/api/config', { method: 'POST', body: patch, withInternalToken: true, timeoutMs: 15000 });
  return res.data ?? { ok: false, version: 0, platforms: {} as never, error: res.error ?? '保存失败' };
}

/** 在实例当前页面内只读探测登录账号（由用户点「确认当前账号」前触发；不经成员权限）。 */
export async function probeMediaAccount(platform: 'bili' | 'douyin'): Promise<{ ok: boolean; accountId?: string; name?: string; code?: string; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; accountId?: string; name?: string; code?: string; missing_reason?: string; error?: string }>('media', '/api/instance/probe_account', { method: 'POST', body: { platform }, withInternalToken: true, timeoutMs: 20000 });
  return { ok: res.ok && res.data?.ok === true, accountId: res.data?.accountId, name: res.data?.name, code: res.data?.code, error: res.data?.missing_reason ?? res.data?.error ?? res.error ?? undefined };
}

export interface MediaConfirmAccountResult {
  ok: boolean;
  platform?: string;
  accountId?: string | null;
  changed?: boolean;
  previousAccount?: string | null;
  account?: string | null;
  invalidated?: OwnerBindInvalidation;
  code?: string;
  error?: string;
}

export async function mediaInstanceAction(
  platform: 'bili' | 'douyin',
  action: 'start' | 'stop' | 'takeover' | 'give_back' | 'confirm_account',
): Promise<MediaResult<{ ok: boolean; error?: string; code?: string } & MediaConfirmAccountResult>> {
  const res = await requestBackend<{ ok?: boolean; error?: string; missing_reason?: string; code?: string } & Partial<MediaConfirmAccountResult>>(
    'media',
    `/api/instance/${action}`,
    { method: 'POST', body: { platform }, withInternalToken: true, timeoutMs: 15000 },
  );
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'instance-action-not-wired');
  return {
    ...res.data,
    ok: res.ok && res.data?.ok !== false,
    error: res.data?.missing_reason ?? res.data?.error ?? res.error ?? undefined,
    code: res.data?.code,
    changed: res.data?.changed ?? false,
    accountId: res.data?.accountId ?? res.data?.account ?? null,
  };
}

export async function decideMediaApproval(id: string, allow: boolean): Promise<{ ok: boolean; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; error?: string }>('media', '/api/approval/decide', { method: 'POST', body: { id, allow }, withInternalToken: true, timeoutMs: 8000 });
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

/** 本人稳定身份核验（只用平台可靠资料，不凭昵称或正文，无法核验按外部）。 */
export async function fetchOwnerLabel(): Promise<MediaResult<{ ok: boolean; label: string }>> {
  const res = await requestBackend<{ ok?: boolean; label?: string }>('media', '/api/owner/label', { timeoutMs: 6000 });
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'owner-label-not-wired');
  return { ok: res.ok && res.data?.ok === true, label: res.data?.label ?? '用户' };
}

export async function verifyOwnerAccount(
  platform: 'bili' | 'douyin',
  accountId: string,
): Promise<MediaResult<{ ok: boolean; verified: boolean; source: 'platform-profile' | 'none'; accountId: string; label?: string; reason?: string }>> {
  const res = await requestBackend<{ ok?: boolean; verified?: boolean; source?: 'platform-profile' | 'none'; accountId?: string; label?: string; reason?: string }>(
    'media', '/api/owner/verify', { method: 'POST', body: { platform, accountId }, withInternalToken: true, timeoutMs: 20000 },
  );
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'owner-verify-not-wired');
  return {
    ok: res.ok && res.data?.ok === true,
    verified: res.ok && res.data?.ok === true && res.data.verified === true && res.data.accountId === accountId,
    source: res.data?.source ?? 'none',
    accountId: res.data?.accountId ?? "",
    label: res.data?.label,
    reason: res.data?.reason,
  };
}

export interface OwnerBindInvalidation {
  creationApprovals?: number;
  pendingTasks: number;
  approvals: number;
  sessions: number;
}
export async function bindOwnerAccounts(
  platform: 'bili' | 'douyin',
  ownerUids: string[],
): Promise<MediaResult<{ ok: boolean; ownerUids: string[]; previousOwnerUids: string[]; invalidated: OwnerBindInvalidation }>> {
  const res = await requestBackend<{ ok?: boolean; ownerUids?: string[]; previousOwnerUids?: string[]; invalidated?: OwnerBindInvalidation }>(
    'media', '/api/owner/bind', { method: 'POST', body: { platform, ownerUids }, withInternalToken: true, timeoutMs: 15000 },
  );
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'owner-bind-not-wired');
  return {
    ok: res.ok && res.data?.ok === true,
    ownerUids: res.data?.ownerUids ?? [],
    previousOwnerUids: res.data?.previousOwnerUids ?? [],
    invalidated: res.data?.invalidated ?? { pendingTasks: 0, approvals: 0, sessions: 0 },
  };
}

// ── P2/P3/P4（仅引擎/登记表：合成事件与合成素材；真实站点适配器未接入）──────────────────

export interface P2WhitelistEntry {
  notify?: boolean;
  relay?: boolean;
  reply?: boolean;
  /** 每段时间最多几条 / 统计时长(秒) / 连续轮数 / 冷却(秒) */
  perWindowMax?: number | null;
  windowSec?: number | null;
  maxRounds?: number | null;
  cooldownSec?: number | null;
}

export interface P2GroupConfig {
  enabled: boolean;
  wake: boolean;
  reply: boolean;
  /** 同一发言人有效交互滑动续期（分钟），期间免重复 @；旁人不续期 */
  holdMinutes: number;
}

export interface P2CommentRules {
  /** 可选过滤（空 = 不过滤，不再必填） */
  works: string[];
  triggers: string[];
  maxPerHour: number;
  cooldownSec: number;
  /** 每日来评唤醒上限（0 = 不唤醒） */
  maxPerDay: number;
  /** 同一评论者 1 小时内最多触发轮数（0 = 不限） */
  perAuthorMaxRounds: number;
}

export interface P2PlatformConfig {
  watch: { dm: boolean; comments: boolean; mentions: boolean };
  whitelist: Record<string, P2WhitelistEntry>;
  blacklist: string[];
  commentRules: P2CommentRules;
  replyLimits: { perContactMax: number; windowSec: number; cooldownSec: number };
  backupDuty: string | null;
  /** 可被点名转交的 UC 成员 id（成员身份域，与外部发件人白名单无关） */
  relayTargets: string[];
  mergeWindowMs: number;
  /** 群独立配置（群 ID → 配置；默认不存在 = 不监听该群） */
  groups: Record<string, P2GroupConfig>;
}

export interface P2TaskRecord {
  source?: string;
  id: string;
  platform: string;
  account: string;
  /** dm / comment / group */
  kind: string;
  conversationId: string;
  workId?: string | null;
  senderId: string;
  references: string[];
  target?: string | null;
  assignee?: string | null;
  state: string;
  notice?: string | null;
  wakeCount: number;
  wakeDelivery?: string | null;
  replyAttempts: number;
  sentMessageId?: string | null;
  relay: boolean;
  owner: boolean;
  createdMs: number;
  updatedMs: number;
  reasonCode?: string | null;
  _ucOrigin?: Record<string, unknown>;
}

export interface P2View {
  ok: boolean;
  phase?: string;
  source?: string;
  platforms?: Record<'bili' | 'douyin', P2PlatformConfig>;
  duties?: Record<'bili' | 'douyin', { duty: { member: string | null; configured?: string; reason?: string | null }; backupDuty: string | null }>;
  tasks?: P2TaskRecord[];
}

export async function fetchP2Config(): Promise<P2View | null> {
  const res = await requestBackend<P2View>('media', '/api/p2/config', { timeoutMs: 6000 });
  return res.ok && res.data?.ok ? res.data : null;
}

export async function saveP2Config(platform: 'bili' | 'douyin', patch: Record<string, unknown>): Promise<{ ok: boolean; error?: string; unsupported?: boolean }> {
  const res = await requestBackend<{ ok?: boolean; error?: string; code?: string }>('media', '/api/p2/config', { method: 'POST', body: { platform, patch }, withInternalToken: true, timeoutMs: 8000 });
  if (isUnsupported(res)) return { ok: false, unsupported: true, error: res.error ?? '接口未接通' };
  return { ok: res.ok && res.data?.ok === true, error: res.data?.error ?? res.data?.code ?? res.error ?? undefined };
}

/** 处理队列：如实展示状态、去重/合并/防自回/手机已回/结果未知的原因码与来源标记。 */
export type InboundStatus = {
  mode: 'disabled' | 'synthetic' | 'real';
  pollIntervalMs?: number | null;
  pendingSynthetic?: number;
  poller?: {running:boolean; rounds:number; lastError?:unknown};
};
export async function fetchInboundStatus(): Promise<InboundStatus | null> {
  const res = await requestBackend<InboundStatus & {ok: boolean}>('media', '/api/inbound/status', { timeoutMs: 5000, withInternalToken:true });
  const d = res.data;
  return res.ok && d?.ok && ['disabled','synthetic','real'].includes(d.mode) ? d : null;
}

export type MediaAsrInstallState = {
  running: boolean;
  phase: 'idle' | 'checking' | 'installing_env' | 'downloading_model' | 'extracting_model' | 'verifying' | 'ready' | 'error' | string;
  message: string;
  error?: string | null;
  startedAt?: string | null;
  finishedAt?: string | null;
};

export type MediaAsrStatus = {
  ok: boolean;
  ready: boolean;
  source: 'managed' | 'env' | 'none';
  managedInstalled: boolean;
  hasPython: boolean;
  hasModel: boolean;
  importsVerified?: boolean | null;
  pythonPath?: string | null;
  modelDir?: string | null;
  managedDir: string;
  diskBytes: number;
  hostTools: { uv: boolean; python: boolean };
  install: MediaAsrInstallState;
};

export async function fetchMediaAsrStatus(verify = false): Promise<MediaAsrStatus | null> {
  const q = verify ? '?verify=1' : '';
  let res = await requestBackend<MediaAsrStatus>('media', `/api/asr/status${q}`, { timeoutMs: verify ? 12000 : 6000, withInternalToken: true });
  if (!res.ok) {
    await ensureMediaService();
    res = await requestBackend<MediaAsrStatus>('media', `/api/asr/status${q}`, { timeoutMs: verify ? 12000 : 6000, withInternalToken: true });
  }
  return res.ok && res.data?.ok ? res.data : null;
}

export async function installMediaAsr(modelUrl?: string): Promise<{ ok: boolean; started?: boolean; error?: string; install?: MediaAsrInstallState }> {
  await ensureMediaService();
  const res = await requestBackend<{ ok: boolean; started?: boolean; error?: string; install?: MediaAsrInstallState }>(
    'media',
    '/api/asr/install',
    { method: 'POST', body: modelUrl ? { modelUrl } : {}, timeoutMs: 10000, withInternalToken: true },
  );
  if (!res.ok || !res.data?.ok) {
    return { ok: false, error: res.data?.error || res.error || '无法启动安装' };
  }
  return res.data;
}

export async function uninstallMediaAsr(): Promise<{ ok: boolean; removed?: boolean; error?: string }> {
  await ensureMediaService();
  const res = await requestBackend<{ ok: boolean; removed?: boolean; error?: string }>(
    'media',
    '/api/asr/uninstall',
    { method: 'POST', body: {}, timeoutMs: 15000, withInternalToken: true },
  );
  if (!res.ok || !res.data?.ok) {
    return { ok: false, error: res.data?.error || res.error || '卸载失败' };
  }
  return res.data;
}
export async function pollMediaInbox(platform: 'bili' | 'douyin') {
  type Poll = InboundStatus & {ok: boolean; collected?: { records: number; events: number; rejected: number }; missing_reason?: string; error?: string };
  const res = await requestBackend<Poll>('media','/api/inbound/poll',{
    method:'POST', body:{ platform }, timeoutMs:25000, withInternalToken:true,
  });
  if (!res.ok || !res.data?.ok || !res.data.collected)
    throw Error(res.data?.missing_reason || res.data?.error || res.error || '未能检查消息');
  return res.data.collected;
}
export async function reconcileMediaReceipt(platform: 'bili'|'douyin', taskId:string, messageId:string) {
  const r = await requestBackend<{ok:boolean;task?:P2TaskRecord;missing_reason?:string}>('media','/api/inbound/receipts',{
    method:'POST',body:{platform,taskId,kind:'delivered',messageId},withInternalToken:true,timeoutMs:6000,
  });
  if(!r.ok || !r.data?.ok || r.data.task?.id!==taskId || r.data.task.sentMessageId!==messageId || r.data.task.state!=='replied')
    throw Error(r.data?.missing_reason || r.error || '没有匹配的送达证据，请先检查当前页面');
}

export async function readCreationReview(id:string, platform:'bili'|'douyin', workId?:string) {
  type Review = {ok:boolean; advanced?:boolean; task?:CreationTask; missing_reason?:string; error?:string};
  const res = await requestBackend<Review>('media', '/api/creation/tasks/' + encodeURIComponent(id) + '/review-readback', {
    method:'POST', body:{platform,workId}, timeoutMs:25000, withInternalToken:true,
  });
  if (!res.ok || !res.data?.ok || !res.data.task || res.data.task.id !== id || res.data.task.platform !== platform)
    throw Error(res.data?.missing_reason || res.data?.error || res.error || '没有可核实的审核记录');
  return res.data;
}

export async function fetchP2Tasks(opts: { platform?: 'bili' | 'douyin'; status?: string; limit?: number } = {}): Promise<MediaResult<{ ok: boolean; tasks: P2TaskRecord[]; source?: string }>> {
  const q = new URLSearchParams();
  if (opts.platform) q.set('platform', opts.platform);
  if (opts.status) q.set('status', opts.status);
  if (opts.limit) q.set('limit', String(opts.limit));
  const query = q.toString();
  const res = await requestBackend<{ ok?: boolean; tasks?: P2TaskRecord[]; source?: string }>('media', `/api/p2/tasks${query ? '?' + query : ''}`, { timeoutMs: 6000, withInternalToken:true });
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'p2-tasks-not-wired');
  return { ok: res.ok && res.data?.ok === true && Array.isArray(res.data.tasks), tasks: res.data?.tasks ?? [], source: res.data?.source };
}

// ── 创作与投稿任务（UC 批准 / 平台上传预审 / 正式提交 / 审核中 / 通过或退回；提交不等于发布）──

export type CreationStage = 'planned' | 'uc-approved' | 'upload-precheck' | 'submitted' | 'reviewing' | 'approved' | 'returned' | 'rejected';
export interface CreationTask {
  id: string;
  platform: string;
  title: string;
  type: string;
  member?: string | null;
  stage: CreationStage;
  createdAt?: number;
  updatedAt?: number;
  submittedAt?: number | null;
  publishedAt?: number | null;
  platformUrl?: string | null;
  returnReason?: string | null;
  approvalId?: string | null;
  resultCode?: string | null;
  note?: string | null;
}

export async function fetchCreationTasks(platform: 'bili' | 'douyin'): Promise<MediaResult<{ ok: boolean; items: CreationTask[] }>> {
  const res = await requestBackend<{ ok?: boolean; items?: CreationTask[] }>('media', `/api/creation/tasks?platform=${platform}`, { timeoutMs: 8000 });
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'creation-tasks-not-wired');
  return { ok: res.ok && res.data?.ok === true, items: res.data?.items ?? [] };
}

export async function createCreationTask(body: { platform: 'bili' | 'douyin'; title: string; type: string; member?: string }): Promise<MediaResult<{ ok: boolean; task: CreationTask }>> {
  const res = await requestBackend<{ ok?: boolean; task?: CreationTask }>('media', '/api/creation/tasks', { method: 'POST', body, withInternalToken: true, timeoutMs: 10000 });
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'creation-create-not-wired');
  return { ok: res.ok && res.data?.ok === true && !!res.data.task, task: res.data?.task as CreationTask, error: res.error ?? undefined } as MediaResult<{ ok: boolean; task: CreationTask }> & { error?: string };
}

export async function decideCreationTask(id: string, platform: 'bili' | 'douyin', approve: boolean): Promise<MediaResult<{ ok: boolean; task: CreationTask }>> {
  const res = await requestBackend<{ ok?: boolean; task?: CreationTask }>('media', `/api/creation/tasks/${encodeURIComponent(id)}/approve`, {
    method: 'POST', body: { taskId: id, platform, approve }, withInternalToken: true, timeoutMs: 10000,
  });
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'creation-approve-not-wired');
  return { ok: res.ok && res.data?.ok === true, task: res.data?.task as CreationTask, error: res.error ?? undefined } as MediaResult<{ ok: boolean; task: CreationTask }> & { error?: string };
}

export async function submitCreationTask(id: string, platform: 'bili' | 'douyin'): Promise<MediaResult<{ ok: boolean; task?: CreationTask; stage?: CreationStage; resultCode?: string; error?: string }>> {
  const res = await requestBackend<{ ok?: boolean; task?: CreationTask; stage?: CreationStage; resultCode?: string; error?: string }>(
    'media', `/api/creation/tasks/${encodeURIComponent(id)}/submit`, { method: 'POST', body: { taskId: id, platform }, withInternalToken: true, timeoutMs: 15000 },
  );
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'creation-submit-not-wired');
  return { ok: res.ok && res.data?.ok === true, ...res.data };
}

export interface CreationSyncResult {
  ok: boolean;
  task?: CreationTask;
  synced?: boolean;
  code?: string;
  missing_reason?: string;
}
export async function syncCreationTask(id: string, platform: 'bili' | 'douyin'): Promise<MediaResult<CreationSyncResult>> {
  const res = await requestBackend<CreationSyncResult>(
    'media', `/api/creation/tasks/${encodeURIComponent(id)}/sync`, { method: 'POST', body: { taskId: id, platform }, withInternalToken: true, timeoutMs: 15000 },
  );
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'creation-sync-not-wired');
  return { ok: res.ok && res.data?.ok === true, ...res.data };
}

export async function simulateCreationStage(id: string, platform: 'bili' | 'douyin', stage: CreationStage, note?: string): Promise<MediaResult<{ ok: boolean; task?: CreationTask; error?: string }>> {
  // 后端 /api/creation/tasks/:id/stage 只接受 upload-precheck..rejected；planned 回退走后端允许的阶段推进表外时不调用，避免误报成功。
  const res = await requestBackend<{ ok?: boolean; task?: CreationTask; error?: string }>(
    'media', `/api/creation/tasks/${encodeURIComponent(id)}/stage`, { method: 'POST', body: { taskId: id, platform, stage, note }, withInternalToken: true, timeoutMs: 10000 },
  );
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'creation-stage-not-wired');
  return { ok: res.ok && res.data?.ok === true, task: res.data?.task, error: res.data?.error ?? res.error ?? undefined };
}

export async function deleteCreationTask(id: string, platform: 'bili' | 'douyin'): Promise<MediaResult<{ ok: boolean }>> {
  const res = await requestBackend<{ ok?: boolean }>(
    'media', `/api/creation/tasks/${encodeURIComponent(id)}?platform=${platform}`, { method: 'DELETE', withInternalToken: true, timeoutMs: 10000 },
  );
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'creation-delete-not-wired');
  return { ok: res.ok && res.data?.ok === true };
}

export interface P3MaterialT {
  platform: 'bili' | 'douyin'; contentId: string; title?: string; restricted?: boolean;
  subtitles?: Array<{ from: number; to: number; text: string }> | null;
  frames?: Array<{ at: number; label: string }>;
  transcript?: Array<{ from: number; to: number; text: string }> | null;
}

/** 仅演示/联验：登记一份合成素材到 console-media 内存（真实站点素材适配器未接入）。 */
export async function putP3Material(m: P3MaterialT): Promise<{ ok: boolean; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; error?: string }>('media', '/api/p3/material', { method: 'POST', body: m, withInternalToken: true, timeoutMs: 6000 });
  return { ok: res.ok && res.data?.ok === true, error: res.data?.error ?? res.error ?? undefined };
}

export async function p3Call(path: 'recognize' | 'subtitles' | 'frame' | 'transcript', body: Record<string, unknown>): Promise<Record<string, unknown>> {
  const res = await requestBackend<Record<string, unknown>>('media', '/api/p3/' + path, { method: 'POST', body, timeoutMs: 8000 });
  return res.data ?? { ok: false, code: 'backend-unreachable', error: res.error ?? '媒体服务不可达' };
}

/** 管理页只读试用：以选定成员身份经 media_call 走一次已实测的只读查询（仍受成员权限/账号确认/实例在线约束）。 */
export async function fetchMediaFrame(member: string, id: string, platform: 'bili'|'douyin') {
  const r = await requestBackend<{ok:boolean;member:string;target:string;mimeType:string;dataBase64:string}>('media','/api/screenshot/fetch',{
    method:'POST',body:{id},headers:{'x-console-member':member},withInternalToken:true,timeoutMs:6000,
  });
  const d = r.data;
  if (!r.ok || !d?.ok || d.member !== member || d.target !== platform+':video' || d.mimeType !== 'image/png' || !d.dataBase64) throw Error('当前帧不可用');
  return 'data:image/png;base64,'+d.dataBase64;
}

export async function mediaReadonlyTrial(memberId: string, platform: 'bili' | 'douyin', op: string, args: Record<string, unknown> = {}): Promise<Record<string, unknown>> {
  const res = await requestBackend<Record<string, unknown>>('media', '/api/media_call', {
    method: 'POST', body: { platform, op, args }, headers: { 'x-console-member': memberId }, withInternalToken: true, timeoutMs: 30000,
  });
  const data = res.data ?? { ok: false, code: 'backend-unreachable', missing_reason: res.error ?? '媒体服务不可达' };
  // 外部工具结果逐条保留 _ucOrigin（来源、防注入提醒与拒绝敏感请求提示），本人直发免提示；前端如实展示，不改写。
  return data;
}

export interface P4Item { platform: string; id: string; permissionPoint: string; policy: string; scope: string; failureCode: string; verification: string; verifiedOnRealSite: boolean; available: boolean; unavailableReasons: string[]; note?: string; syntheticReady?: boolean; }

export async function fetchP4Catalog(platform: 'bili' | 'douyin'): Promise<P4Item[] | null> {
  // 管理页只持内部凭条、没有成员身份：只读取元数据（policy=deny / available=false）；实际调用仍须认证成员。
  const res = await requestBackend<{ ok?: boolean; items?: P4Item[]; metaOnly?: boolean }>('media', '/api/p4/catalog', { method: 'POST', body: { platform }, withInternalToken: true, timeoutMs: 6000 });
  return res.ok && res.data?.ok ? (res.data.items ?? []) : null;
}

export async function fetchMediaAudit(limit = 80): Promise<Array<Record<string, unknown>>> {
  const res = await requestBackend<{ ok?: boolean; items?: Array<Record<string, unknown>> }>('media', `/api/audit?limit=${limit}`, { timeoutMs: 6000, withInternalToken: true });
  return res.ok && res.data?.ok ? (res.data.items ?? []) : [];
}

/** 桌面端媒体实例状态（Tauri 侧，不经过 console-media） */
export async function invokeMediaStatus(): Promise<Record<string, unknown> | null> {
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  try { return await invoke<Record<string, unknown>>('media_status'); } catch { return null; }
}

export async function invokeMediaEnsure(platform: 'bili' | 'douyin'): Promise<{ ok: boolean; error?: string }> {
  const invoke = getTauriInvoke();
  if (!invoke) return { ok: false, error: '桌面端不可用' };
  try { await invoke('media_ensure', { platform }); return { ok: true }; } catch (e) { return { ok: false, error: String(e) }; }
}

export async function invokeMediaDestroy(platform: 'bili' | 'douyin'): Promise<void> {
  const invoke = getTauriInvoke();
  if (invoke) { try { await invoke('media_destroy', { platform }); } catch { /* ignore */ } }
}

export async function invokeMediaSetBounds(
  platform: 'bili' | 'douyin',
  visible: boolean,
  x: number,
  y: number,
  width: number,
  height: number,
  overlays: Array<{ x: number; y: number; width: number; height: number; radius?: number }> = [],
): Promise<void> {
  const invoke = getTauriInvoke();
  if (invoke) {
    try {
      await invoke('media_set_bounds', { platform, visible, x, y, width, height, overlays });
    } catch {
      /* ignore */
    }
  }
}

export async function invokeMediaMute(platform: 'bili' | 'douyin', muted: boolean): Promise<{ ok: boolean; error?: string }> {
  const invoke = getTauriInvoke();
  if (!invoke) return { ok: false, error: '桌面端不可用' };
  try { await invoke('media_set_muted', { platform, muted }); return { ok: true }; } catch (e) { return { ok: false, error: String(e) }; }
}

/** 导航媒体实例到允许的平台页面（仅两平台首页/本人页；用于账号确认前打开正确的页面）。 */
export async function invokeMediaNavigate(platform: 'bili' | 'douyin', url: string): Promise<{ ok: boolean; error?: string }> {
  const invoke = getTauriInvoke();
  if (!invoke) return { ok: false, error: '桌面端不可用' };
  try { await invoke('media_navigate', { platform, url }); return { ok: true }; } catch (e) { return { ok: false, error: String(e) }; }
}

/** 通知桌面端刷新注册到 console-media 的信息（通道地址/令牌只走 Tauri 内部，不暴露给页面）。 */
export async function registerMediaBridge(): Promise<void> {
  const invoke = getTauriInvoke();
  if (invoke) { try { await invoke('media_register_bridge'); } catch { /* ignore */ } }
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

/**
 * 在**用户选定的空目录**里新建仓库并登记（dot #4712）。
 *
 * ⚠️ 后端只做最小 `git init`：目录必须已存在且为空，不替你建目录、不覆盖文件；
 * 已有仓库的目录会被拒（那种情况走 `addGitRepo`）；仓库内的路径会被拒；
 * 不做首提、不接远端。
 */
export async function createGitRepo(
  path: string,
): Promise<{ ok: boolean; path?: string; branch?: string; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; path?: string; branch?: string; error?: string }>(
    'git',
    '/api/repos/init',
    {
      method: 'POST',
      body: { path },
      timeoutMs: 30000,
    },
  );
  return {
    ok: res.ok && res.data?.ok !== false,
    path: res.data?.path,
    branch: res.data?.branch,
    error: res.data?.error ?? res.error ?? undefined,
  };
}

/**
 * 克隆远端仓库到本机并直接登记（2026-12-09 补）。
 *
 * ⚠️ 目标目录必须不存在或为空 —— 后端会拒，不替用户清理。
 */
export async function cloneGitRepo(
  url: string,
  dest: string,
): Promise<{ ok: boolean; path?: string; head?: string; branch?: string; error?: string }> {
  const res = await requestBackend<{
    ok?: boolean;
    path?: string;
    head?: string;
    branch?: string;
    error?: string;
  }>('git', '/api/repos/clone', {
    method: 'POST',
    body: { url, dest },
    // 克隆要走网络，给足时间
    timeoutMs: 300000,
  });
  return {
    ok: res.ok && res.data?.ok !== false,
    path: res.data?.path,
    head: res.data?.head,
    branch: res.data?.branch,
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
  limit = 0,
): Promise<{ ok: boolean; graph?: GitGraph; error?: string }> {
  const res = await requestBackend<GitGraph & { ok?: boolean; error?: string }>(
    'git',
    `/api/graph?repo=${encodeURIComponent(repo)}&limit=${limit}`,
    { timeoutMs: 60000 },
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
  /** 合并提交看哪一边：1 = 目标分支那边，2 = 带进来的那边；不给走后端默认 */
  parent?: number,
): Promise<{ ok: boolean; show?: GitShow; error?: string }> {
  const res = await requestBackend<GitShow & { ok?: boolean; error?: string }>(
    'git',
    `/api/show?repo=${encodeURIComponent(repo)}&sha=${encodeURIComponent(sha)}&maxBytes=${maxBytes}` +
      (parent ? `&parent=${parent}` : ''),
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

// ── Git 写操作与归因（2026-12-09）──────────────────────────────────────────
//
// ⚠️ 全部返回 `{ ok, code?, error?, ... }`，**不抛异常** —— 调用方要按 code 分支：
//   no-identity     没成员卡认领这个仓库 → UC 里提交/推送必须带身份（跟记忆库条目一个口径）
//   dirty-worktree  有未提交改动挡住切分支 → 提示先提交或暂存，**不替用户丢改动**
//   merge-conflict  合并冲突 → 走冲突面板，conflicted 是文件列表
//   diverged        pull 时两边各有新提交 → 告知分叉，走合并流程，**不偷偷改历史**
//   push-rejected   推送被拒 → 说明原因，**不自动强推**
//   not-registered  仓库没登记过

/** 统一错误码 —— 前端按这个分支，别按 error 文案匹配 */
export type GitErrorCode =
  | 'bad-args'
  | 'not-found'
  | 'not-a-repo'
  | 'forbidden-path'
  | 'git-unavailable'
  | 'not-registered'
  | 'no-identity'
  | 'dirty-worktree'
  | 'merge-conflict'
  | 'diverged'
  | 'push-rejected'
  | 'git-failed'
  // GitHub 侧（gh CLI 那一层）
  | 'gh-not-installed'
  | 'gh-not-logged-in'
  | 'gh-offline'
  | 'gh-forbidden'
  | 'gh-rate-limited'
  | 'gh-failed'
  | 'need-confirm'
  /** 预览之后目标/提交变了：重新预览再确认（#4767①） */
  | 'stale-preview'
  /** 真推之前没给预览基线（#4777①） */
  | 'need-preview'
  /** 多条本地分支同指一个提交，必须明确选一条（#4777③） */
  | 'ambiguous-target'
  /** 已经停在没解完的合并 / cherry-pick 里（#4777④） */
  | 'conflict-pending'
  /** 试图把合并提交当普通提交复制（#4777④） */
  | 'merge-commit'
  /** 写接口缺本机凭条或凭条对不上（2026-12-11 复审 H1） */
  | 'need-internal'
  /** worktree 目标嵌套在已有仓库/工作树内 */
  | 'worktree-nested'
  /** worktree 处于锁定状态，需先解锁 */
  | 'locked-worktree'
  | 'unknown';

/**
 * 从失败响应里取出错误码和文案。
 *
 * ⚠️ 参数类型故意写宽（`data?: unknown`）而不是 `ProxyResponse<T>` 或具体接口类型：
 * `ProxyResponse<T>` 的 `data` 是 `T | null`、`error` 是 `string | null`（必填可空，不是可选），
 * 各接口的具体类型（`GitAttribution & { ok?: boolean }` 等）既不能赋给 `Record<string, unknown>`，
 * 也不满足带 `code`/`error` 字段的泛型约束 —— 写死任何一种都会全量报 TS2345。
 * 所以这里只读两个字段，形状在函数内部收窄。
 */
function gitError(res: { ok: boolean; data?: unknown; error?: string | null }): {
  code: GitErrorCode;
  error: string;
} {
  const data = (res.data ?? {}) as { code?: unknown; error?: unknown };
  const raw = typeof data.code === 'string' ? data.code : '';
  const known: GitErrorCode[] = [
    'bad-args',
    'not-found',
    'not-a-repo',
    'forbidden-path',
    'git-unavailable',
    'not-registered',
    'no-identity',
    'dirty-worktree',
    'merge-conflict',
    'diverged',
    'push-rejected',
    'git-failed',
    'gh-not-installed',
    'gh-not-logged-in',
    'gh-offline',
    'gh-forbidden',
    'gh-rate-limited',
    'gh-failed',
    'need-confirm',
    'stale-preview',
    'need-preview',
    'ambiguous-target',
    'conflict-pending',
    'merge-commit',
    'need-internal',
    'worktree-nested',
    'locked-worktree',
  ];
  const code = (known.find((k) => k === raw) ?? 'unknown') as GitErrorCode;
  const error = (typeof data.error === 'string' ? data.error : null) ?? res.error ?? '未知错误';
  return { code, error };
}

/**
 * 读工作区文件全文（只读）。
 *
 * 冲突「自己改」用它做底稿：按冲突标记范围替换，保留未冲突行。
 * ⚠️ 返回的 `truncated` 为 true 时内容不全，**不能拿去写回**（调用方要拦）。
 */
export async function fetchGitFile(
  repo: string,
  path: string,
): Promise<{ ok: boolean; file?: GitFile; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitFile & { ok?: boolean }>(
    'git',
    `/api/file?repo=${encodeURIComponent(repo)}&path=${encodeURIComponent(path)}`,
    { timeoutMs: 15000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, file: res.data ?? undefined };
}

/**
 * 历史中间点合并（定案 #4750）：以 `targetSha` 为起点**另建一条本地分支**再合并。
 *
 * 原分支与其后续提交不动；冲突时返回 `merge-conflict` + 文件列表并停在合并中。
 */
export async function mergeGitIntoCommit(
  repo: string,
  targetSha: string,
  source: string,
  agentId: string,
  agentName: string,
  /** 多条分支同指这个提交时**必须明确给一条**（#4777③）；只有一条时可省略 */
  targetBranch?: string,
): Promise<{
  ok: boolean;
  result?: {
    /** 只有真建了临时分支才有 */
    newBranch?: string;
    originalBranch?: string;
    target?: string;
    source?: string;
    createdBranch?: boolean;
    /** `noop` = 已经包含、什么都没做；`branch` = 目标是分支末端，走普通合并（#4767③） */
    mode?: 'noop' | 'branch';
    alreadyMerged?: boolean;
    targetBranch?: string;
  };
  conflicted?: string[];
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<{
    ok?: boolean;
    code?: string;
    error?: string;
    conflicted?: string[];
    newBranch?: string;
    originalBranch?: string;
    target?: string;
    source?: string;
    createdBranch?: boolean;
    mode?: string;
    alreadyMerged?: boolean;
    targetBranch?: string;
  }>('git', '/api/merge/into-commit', {
    method: 'POST',
    body: { repo, targetSha, source, agentId, agentName, ...(targetBranch ? { targetBranch } : {}) },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) {
    const d = res.data;
    if (d?.code === 'merge-conflict') {
      return {
        ok: false,
        code: 'merge-conflict',
        error: d.error ?? '合并有冲突',
        conflicted: d.conflicted ?? [],
      };
    }
    return { ok: false, ...gitError(res) };
  }
  const mode = res.data?.mode;
  return {
    ok: true,
    result: {
      newBranch: res.data?.newBranch || undefined,
      originalBranch: res.data?.originalBranch ?? '',
      target: res.data?.target ?? '',
      source: res.data?.source ?? '',
      createdBranch: res.data?.createdBranch ?? false,
      mode: mode === 'noop' || mode === 'branch' ? mode : undefined,
      alreadyMerged: res.data?.alreadyMerged ?? false,
      targetBranch: res.data?.targetBranch,
    },
  };
}

/** 按文件丢弃未提交改动（必须显式传 paths 与 confirm:true，不默认全丢） */
export async function discardGitChanges(
  repo: string,
  paths: string[],
): Promise<{ ok: boolean; result?: import('./types').GitDiscardResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{
    ok?: boolean;
    code?: string;
    error?: string;
    discarded?: string[];
    remainingDirty?: boolean;
  }>('git', '/api/discard', {
    method: 'POST',
    body: { repo, paths, confirm: true },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, ...gitError(res) };
  }
  return {
    ok: true,
    result: {
      discarded: res.data?.discarded ?? paths,
      remainingDirty: Boolean(res.data?.remainingDirty),
    },
  };
}

/** 临时搁置当前工作区改动（git stash push -u） */
export async function stashGitPush(
  repo: string,
  message?: string,
): Promise<{ ok: boolean; result?: import('./types').GitStashPushResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{
    ok?: boolean;
    code?: string;
    error?: string;
    stashed?: boolean;
    branch?: string;
    stashCount?: number;
    stashes?: import('./types').GitStashEntry[];
  }>('git', '/api/stash/push', {
    method: 'POST',
    body: message ? { repo, message } : { repo },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, ...gitError(res) };
  }
  return {
    ok: true,
    result: {
      stashed: Boolean(res.data?.stashed),
      branch: res.data?.branch ?? '',
      stashCount: res.data?.stashCount ?? 0,
      stashes: res.data?.stashes ?? [],
    },
  };
}

/** 恢复临时搁置的改动（git stash pop） */
export async function stashGitPop(
  repo: string,
  stashRef?: string,
): Promise<{ ok: boolean; result?: import('./types').GitStashPopResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{
    ok?: boolean;
    code?: string;
    error?: string;
    restored?: boolean;
    branch?: string;
    stashCount?: number;
    stashes?: import('./types').GitStashEntry[];
  }>('git', '/api/stash/pop', {
    method: 'POST',
    body: stashRef ? { repo, stashRef } : { repo },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, ...gitError(res) };
  }
  return {
    ok: true,
    result: {
      restored: Boolean(res.data?.restored),
      branch: res.data?.branch ?? '',
      stashCount: res.data?.stashCount ?? 0,
      stashes: res.data?.stashes ?? [],
    },
  };
}

/** 退回到指定历史提交：明确区分「生成新提交（revert）」与「恢复当时提交（reset）」 */
export async function rollbackGitCommit(
  repo: string,
  sha: string,
  mode: 'revert' | 'reset',
  agentId: string,
  agentName: string,
): Promise<{ ok: boolean; result?: import('./types').GitRollbackResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{
    ok?: boolean;
    code?: string;
    error?: string;
    mode?: 'revert' | 'reset';
    branch?: string;
    before?: string;
    after?: string;
    short?: string;
    target?: string;
  }>('git', '/api/rollback', {
    method: 'POST',
    body: { repo, sha, mode, confirm: true, agentId, agentName },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, ...gitError(res) };
  }
  return {
    ok: true,
    result: {
      mode: res.data?.mode ?? mode,
      branch: res.data?.branch ?? '',
      before: res.data?.before ?? '',
      after: res.data?.after ?? sha,
      short: res.data?.short ?? sha.slice(0, 7),
      target: res.data?.target ?? sha,
    },
  };
}

/**
 * 复制**单个提交**到某个历史提交上（真 cherry-pick，定案 #4752）。
 *
 * 只复制选中的那一个提交、不合并整条分支；以 target 为起点另建本地分支，原分支不动。
 * 冲突时返回 `merge-conflict` + 文件列表并停在 cherry-pick 中。
 */
export async function cherryPickCommit(
  repo: string,
  targetSha: string,
  commitSha: string,
  agentId: string,
  agentName: string,
  targetBranch?: string,
): Promise<{
  ok: boolean;
  result?: {
    /** 只有真建了临时分支才有 */
    newBranch?: string;
    targetBranch?: string;
    cleanupWarning?: string;
    originalBranch: string;
    target: string;
    picked: string;
    cherryPicked: boolean;
    /** 这一笔的改动已经在目标里，什么都没做（#4767「空 cherry-pick 别卡」） */
    alreadyApplied?: boolean;
    mode?: 'noop';
  };
  conflicted?: string[];
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<{
    ok?: boolean;
    code?: string;
    error?: string;
    conflicted?: string[];
    newBranch?: string;
    targetBranch?: string;
    cleanupWarning?: string;
    originalBranch?: string;
    target?: string;
    picked?: string;
    cherryPicked?: boolean;
    alreadyApplied?: boolean;
    mode?: string;
  }>('git', '/api/cherry-pick', {
    method: 'POST',
    body: { repo, targetSha, commitSha, agentId, agentName, targetBranch },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) {
    const d = res.data;
    if (d?.code === 'merge-conflict') {
      return {
        ok: false,
        code: 'merge-conflict',
        error: d.error ?? '复制改动有冲突',
        conflicted: d.conflicted ?? [],
      };
    }
    return { ok: false, ...gitError(res) };
  }
  return {
    ok: true,
    result: {
      newBranch: res.data?.newBranch || undefined,
      targetBranch: res.data?.targetBranch || undefined,
      cleanupWarning: res.data?.cleanupWarning || undefined,
      originalBranch: res.data?.originalBranch ?? '',
      target: res.data?.target ?? '',
      picked: res.data?.picked ?? '',
      cherryPicked: res.data?.cherryPicked ?? false,
      alreadyApplied: res.data?.alreadyApplied ?? false,
      mode: res.data?.mode === 'noop' ? 'noop' : undefined,
    },
  };
}

/** 两个提交之间的差异（Shift 双选 → 对比用）。 */
export async function fetchGitDiffBetween(
  repo: string,
  from: string,
  to: string,
): Promise<{
  ok: boolean;
  result?: { from: string; to: string; files: { path: string; oldPath: string | null; status?: string }[]; patch: string; truncated: boolean; totalBytes: number };
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<{
    ok?: boolean;
    from?: string;
    to?: string;
    files?: { path: string; oldPath: string | null; status?: string }[];
    patch?: string;
    truncated?: boolean;
    totalBytes?: number;
  }>('git', `/api/diff-between?repo=${encodeURIComponent(repo)}&from=${encodeURIComponent(from)}&to=${encodeURIComponent(to)}`, {
    timeoutMs: 30000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return {
    ok: true,
    result: {
      from: res.data?.from ?? '',
      to: res.data?.to ?? '',
      files: res.data?.files ?? [],
      patch: res.data?.patch ?? '',
      truncated: res.data?.truncated ?? false,
      totalBytes: res.data?.totalBytes ?? 0,
    },
  };
}
/** 某条分支的上游（`origin/main`）；没有就是 null。推送远端要按**所选分支**的上游取。 */
export async function fetchGitBranchUpstream(
  repo: string,
  branch: string,
): Promise<{ ok: boolean; upstream?: string | null }> {
  const res = await requestBackend<{ ok?: boolean; upstream?: string | null }>(
    'git',
    `/api/branch/upstream?repo=${encodeURIComponent(repo)}&branch=${encodeURIComponent(branch)}`,
    { timeoutMs: 10000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false };
  return { ok: true, upstream: res.data?.upstream ?? null };
}

/**
 * **某条分支自己**的同步状态（ahead/behind/上游/提交数）。
 *
 * ⚠️ 同步面板打开时用它，别拿页面当前分支的 `git status` 顶替（#4767①）。
 */
export async function fetchGitBranchStatus(
  repo: string,
  branch: string,
): Promise<{ ok: boolean; status?: GitBranchStatus; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitBranchStatus & { ok?: boolean }>(
    'git',
    `/api/branch/status?repo=${encodeURIComponent(repo)}&branch=${encodeURIComponent(branch)}`,
    { timeoutMs: 15000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, status: res.data ?? undefined };
}

/** 读合并态：还在合并吗、还剩哪些文件、源和目标是谁（重进页面恢复用）。 */
export async function fetchGitMergeState(
  repo: string,
): Promise<{ ok: boolean; state?: GitMergeState; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; state?: GitMergeState }>(
    'git',
    `/api/merge/state?repo=${encodeURIComponent(repo)}`,
    { timeoutMs: 10000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, state: res.data?.state };
}

/** 读某仓库的归因记录（谁提交的、谁推送的）。 */
export async function fetchGitAttribution(
  repo: string,
): Promise<{ ok: boolean; attribution?: GitAttribution; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitAttribution & { ok?: boolean }>(
    'git',
    `/api/attribution?repo=${encodeURIComponent(repo)}`,
    { timeoutMs: 15000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, attribution: res.data ?? undefined };
}

/** 读某个文件的工作区改动（未提交虚化节点双击打开用）。 */
export async function fetchGitDiff(
  repo: string,
  path: string,
  maxBytes = 256 * 1024,
  stagedOnly = false,
): Promise<{ ok: boolean; diff?: GitDiff; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitDiff & { ok?: boolean }>(
    'git',
    `/api/diff?repo=${encodeURIComponent(repo)}&path=${encodeURIComponent(path)}&maxBytes=${maxBytes}${stagedOnly ? '&stagedOnly=1' : ''}`,
    { timeoutMs: 20000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, diff: res.data ?? undefined };
}

/**
 * 提交勾选的文件。⚠️ `paths` 必填且不默认全选 —— 空数组后端会拒。
 * 提交不自动推送。
 */
export interface GitStagedCommitSnapshot {
  branch: string;
  head: string;
  entries: Array<{
    path: string;
    status: string;
    oldPath: string | null;
    mode: string;
    blob: string;
  }>;
}

export async function commitGit(
  repo: string,
  paths: string[],
  message: string,
  agentId: string,
  agentName: string,
  stagedOnly = false,
  snapshot?: GitStagedCommitSnapshot,
): Promise<{ ok: boolean; result?: GitCommitResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitCommitResult & { ok?: boolean }>('git', '/api/commit', {
    method: 'POST',
    body: {
      repo,
      paths,
      message,
      agentId,
      agentName,
      ...(stagedOnly ? { stagedOnly: true } : {}),
      ...(stagedOnly && snapshot ? { snapshot } : {}),
    },
    timeoutMs: 30000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data ?? undefined };
}

export async function createGitTag(
  repo: string, sha: string, name: string, agentId: string, agentName: string,
): Promise<{ ok: boolean; error?: string }> {
  const res = await requestBackend<{ ok?: boolean }>('git', '/api/tag/create', {
    method: 'POST',
    body: { repo, sha, name, agentId, agentName },
    timeoutMs: 15000,
  });
  return res.ok && res.data?.ok !== false ? { ok: true } : { ok: false, ...gitError(res) };
}

/** 从任意已有提交建分支（不一定从最新那笔）。 */
export async function createGitBranch(
  repo: string,
  fromSha: string,
  name: string,
  checkout: boolean,
  agentId: string,
  agentName: string,
): Promise<{ ok: boolean; result?: GitBranchCreateResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitBranchCreateResult & { ok?: boolean }>('git', '/api/branch/create', {
    method: 'POST',
    body: { repo, fromSha, name, checkout, agentId, agentName },
    timeoutMs: 20000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data ?? undefined };
}

/** 切分支。⚠️ 未提交改动挡住时后端返 `dirty-worktree`，前端提示先提交或暂存。 */
export async function checkoutGitBranch(
  repo: string,
  name: string,
  agentId: string,
  agentName: string,
): Promise<{ ok: boolean; result?: GitBranchCheckoutResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitBranchCheckoutResult & { ok?: boolean }>('git', '/api/branch/checkout', {
    method: 'POST',
    body: { repo, name, agentId, agentName },
    timeoutMs: 20000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data ?? undefined };
}

/** 合并预览：只读，列出会带进去的提交和文件，不执行合并。 */
export async function previewGitMerge(
  repo: string,
  source: string,
  target: string,
): Promise<{ ok: boolean; preview?: GitMergePreview; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitMergePreview & { ok?: boolean }>('git', '/api/merge/preview', {
    method: 'POST',
    body: { repo, source, target },
    timeoutMs: 30000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, preview: res.data ?? undefined };
}

/**
 * 执行合并：source 合进 target（target 是接收方被更新，source 不动）。
 * ⚠️ 冲突时 `code === 'merge-conflict'` 且 `conflicted` 是文件列表 —— 前端据此开冲突面板。
 */
export async function mergeGit(
  repo: string,
  source: string,
  target: string,
  agentId: string,
  agentName: string,
): Promise<{
  ok: boolean;
  result?: GitMergeResult;
  conflicted?: string[];
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<GitMergeResult & { ok?: boolean; conflicted?: string[] }>('git', '/api/merge', {
    method: 'POST',
    body: { repo, source, target, agentId, agentName },
    timeoutMs: 60000,
  });
  if (!res.ok || res.data?.ok === false) {
    const e = gitError(res);
    return { ok: false, ...e, conflicted: res.data?.conflicted };
  }
  return { ok: true, result: res.data ?? undefined };
}

/** 逐文件解冲突。⚠️ `manual` 会整份覆盖文件，`content` 必须是完整内容。 */
export async function resolveGitMerge(
  repo: string,
  file: string,
  choice: 'ours' | 'theirs' | 'manual',
  content?: string,
): Promise<{ ok: boolean; result?: GitMergeResolveResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitMergeResolveResult & { ok?: boolean }>('git', '/api/merge/resolve', {
    method: 'POST',
    body: { repo, file, choice, ...(content !== undefined ? { content } : {}) },
    timeoutMs: 20000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data ?? undefined };
}

/** 取消合并，回到合并前状态。 */
interface GitAbortResult {
  ok?: boolean;
  aborted?: boolean;
  pendingBranch?: string;
  warning?: string;
}

export async function abortGitMerge(repo: string): Promise<{
  ok: boolean; result?: GitAbortResult; code?: GitErrorCode; error?: string;
}> {
  const res = await requestBackend<GitAbortResult>('git', '/api/merge/abort', {
    method: 'POST',
    body: { repo },
    timeoutMs: 20000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data ?? undefined };
}

/**
 * 冲突全解完后真正完成合并（2026-12-09 补）。
 *
 * ⚠️ 逐文件 resolve 只是把文件暂存，仓库还停在 MERGING；不调这个就没有合并提交，
 * 画布上也不会长出那颗汇合节点。
 */
export async function finishGitMerge(
  repo: string,
  agentId: string,
  agentName: string,
): Promise<{ ok: boolean; result?: { sha?: string; short?: string; branch?: string }; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ sha?: string; short?: string; branch?: string; ok?: boolean }>(
    'git',
    '/api/merge/finish',
    {
      method: 'POST',
      body: { repo, agentId, agentName },
      timeoutMs: 30000,
    },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data ?? undefined };
}

/** 只更新远端引用，**不碰工作区**。 */
export async function fetchGitRemote(
  repo: string,
  remote = 'origin',
): Promise<{ ok: boolean; result?: GitFetchResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitFetchResult & { ok?: boolean }>('git', '/api/fetch', {
    method: 'POST',
    body: { repo, remote },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data ?? undefined };
}

/**
 * 把远端改动带回本地。
 * ⚠️ 分叉时后端返 `code:'diverged'` + `diverged` 两侧信息，**不偷偷改历史** ——
 * 前端要告知用户并走合并流程。
 */
export async function pullGit(
  repo: string,
  agentId: string,
  agentName: string,
  remote = 'origin',
): Promise<{
  ok: boolean;
  result?: GitPullResult;
  diverged?: GitPullDiverged;
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<GitPullResult & { ok?: boolean } & Partial<GitPullDiverged>>('git', '/api/pull', {
    method: 'POST',
    body: { repo, remote, agentId, agentName },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) {
    const e = gitError(res);
    const d = res.data;
    return {
      ok: false,
      ...e,
      diverged:
        e.code === 'diverged'
          ? {
              ahead: d?.ahead ?? 0,
              behind: d?.behind ?? 0,
              localOnly: d?.localOnly ?? [],
              remoteOnly: d?.remoteOnly ?? [],
            }
          : undefined,
    };
  }
  return { ok: true, result: res.data ?? undefined };
}

/**
 * 推送。⚠️ 被拒时返 `push-rejected`，**不自动强推**。
 *
 * `confirmed` 必须是 `true` 才真发 —— 推送是写操作，调用方必须先弹二次确认
 * （后端也拦一道：缺 `confirm:true` 返 `need-confirm`）。
 *
 * 只推**已提交**的内容：工作区未提交的改动不会被带走，响应里的 `uncommitted`
 * 如实告诉前端「有未提交改动没推上去」。
 */
/**
 * 推送预览（dryRun）：只算「要推什么」，**不发任何写请求**（定案 #4759 两段式第一步）。
 */
export async function previewGitPush(
  repo: string,
  agentId: string,
  agentName: string,
  remote = 'origin',
  branch?: string,
): Promise<{
  ok: boolean;
  result?: {
    remote: string;
    branch: string;
    /** 远端那边这条分支叫什么（异名上游时跟本地名不同） */
    targetBranch: string;
    head: string;
    shas: string[];
    /** 这次一共多少笔（`shas` 超过 500 会被截断） */
    total: number;
    truncated: boolean;
    firstPush: boolean;
    uncommitted: boolean;
  };
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<{
    ok?: boolean;
    remote?: string;
    branch?: string;
    targetBranch?: string;
    head?: string;
    shas?: string[];
    total?: number;
    truncated?: boolean;
    firstPush?: boolean;
    uncommitted?: boolean;
  }>('git', '/api/push', {
    method: 'POST',
    body: { repo, remote, ...(branch ? { branch } : {}), agentId, agentName, dryRun: true },
    timeoutMs: 30000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return {
    ok: true,
    result: {
      remote: res.data?.remote ?? '',
      branch: res.data?.branch ?? '',
      targetBranch: res.data?.targetBranch ?? res.data?.branch ?? '',
      head: res.data?.head ?? '',
      shas: res.data?.shas ?? [],
      total: res.data?.total ?? res.data?.shas?.length ?? 0,
      truncated: res.data?.truncated ?? false,
      firstPush: res.data?.firstPush ?? false,
      uncommitted: res.data?.uncommitted ?? false,
    },
  };
}
export async function pushGit(
  repo: string,
  agentId: string,
  agentName: string,
  remote = 'origin',
  branch?: string,
  confirmed = false,
  /** 预览时看到的目标与提交：后端核一遍，对不上就报预览过期（#4767①） */
  expect?: GitPushExpectation,
): Promise<{
  ok: boolean;
  result?: GitPushResult;
  uncommitted?: boolean;
  code?: GitErrorCode;
  error?: string;
}> {
  if (!confirmed) {
    return { ok: false, code: 'need-confirm', error: '推送要先二次确认。' };
  }
  const res = await requestBackend<GitPushResult & { ok?: boolean; uncommitted?: boolean }>('git', '/api/push', {
    method: 'POST',
    body: {
      repo,
      remote,
      ...(branch ? { branch } : {}),
      agentId,
      agentName,
      confirm: true,
      ...(expect?.head ? { expectHead: expect.head } : {}),
      ...(expect?.branch ? { expectBranch: expect.branch } : {}),
      ...(expect?.remote ? { expectRemote: expect.remote } : {}),
      ...(expect?.targetBranch ? { expectTarget: expect.targetBranch } : {}),
    },
    timeoutMs: 180000,
  });
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, ...gitError(res), uncommitted: res.data?.uncommitted };
  }
  return { ok: true, result: res.data ?? undefined, uncommitted: res.data?.uncommitted };
}

// ── GitHub 侧（2026-12-10）──────────────────────────────────────────────────
//
// 全部经后端 → gh CLI。**远端层只在「已登录且联网」时显示**（#4690）：
// 断网或未登录就隐藏远端层和纯远端仓库，不删仓库、不退出账号，本地 Git 照常。

/** gh 装没装、联网没、登录没。 */
export async function fetchGitHubStatus(): Promise<{
  ok: boolean;
  status?: GitHubStatus;
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<GitHubStatus & { ok?: boolean }>('git', '/api/github/status', {
    timeoutMs: 15000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, status: res.data ?? undefined };
}

/**
 * 发起 GitHub 登录（设备码流程）。
 *
 * 返回一次性码和授权 URL；用户去浏览器输码，前端轮询 `fetchGitHubLoginStatus`。
 * ⚠️ 已知副作用：gh 会把一次性码复制到用户剪贴板。
 */
export async function startGitHubLogin(): Promise<{
  ok: boolean;
  session?: GitHubLoginSession;
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<GitHubLoginSession & { ok?: boolean }>('git', '/api/github/login/start', {
    method: 'POST',
    body: {},
    timeoutMs: 20000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, session: res.data ?? undefined };
}

export async function fetchGitHubLoginStatus(): Promise<{ ok: boolean; session?: GitHubLoginSession }> {
  const res = await requestBackend<GitHubLoginSession & { ok?: boolean }>('git', '/api/github/login/status', {
    timeoutMs: 8000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false };
  return { ok: true, session: res.data ?? undefined };
}

export async function cancelGitHubLogin(): Promise<{ ok: boolean; session?: GitHubLoginSession }> {
  const res = await requestBackend<GitHubLoginSession & { ok?: boolean }>('git', '/api/github/login/cancel', {
    method: 'POST',
    body: {},
    timeoutMs: 8000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false };
  return { ok: true, session: res.data ?? undefined };
}

export async function logoutGitHub(): Promise<{ ok: boolean; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; loggedOut?: boolean; error?: string }>('git', '/api/github/logout', {
    method: 'POST',
    body: {},
    timeoutMs: 20000,
  });
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, error: res.data?.error ?? res.error ?? '退出登录失败' };
  }
  return { ok: true };
}

/** 本地仓库 ↔ 远端仓库的关联（按 remote URL 归一化，不按路径）。 */
export async function fetchGitHubLinks(): Promise<{
  ok: boolean;
  links?: GitHubRemoteLink[];
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<{ ok?: boolean; links?: GitHubRemoteLink[] }>('git', '/api/github/links', {
    timeoutMs: 15000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, links: res.data?.links ?? [] };
}

/** 本人账号下能看到的仓库。 */
export async function fetchGitHubRepos(limit = 50): Promise<{
  ok: boolean;
  repos?: GitHubRepo[];
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<{ ok?: boolean; repos?: GitHubRepo[] }>(
    'git',
    `/api/github/repos?limit=${limit}`,
    { timeoutMs: 30000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, repos: res.data?.repos ?? [] };
}

/** GitHub 风格仓库搜索。 */
export async function searchGitHubRepos(
  query: string,
  limit = 20,
): Promise<{ ok: boolean; results?: GitHubSearchRepo[]; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; results?: GitHubSearchRepo[] }>(
    'git',
    `/api/github/search?q=${encodeURIComponent(query)}&limit=${limit}`,
    { timeoutMs: 30000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, results: res.data?.results ?? [] };
}

/** 仓库详情（外部仓库也用它）。 */
export async function fetchGitHubRepo(
  owner: string,
  name: string,
): Promise<{ ok: boolean; repo?: GitHubRepo; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; repo?: GitHubRepo }>(
    'git',
    `/api/github/repo?owner=${encodeURIComponent(owner)}&name=${encodeURIComponent(name)}`,
    { timeoutMs: 30000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, repo: res.data?.repo };
}

/** 远端提交图（不克隆）—— 外部仓库独立画布用（默认 limit=0 拉全量）。 */
export async function fetchGitHubRepoGraph(
  owner: string,
  name: string,
  limit = 0,
): Promise<{ ok: boolean; graph?: GitHubRemoteGraph; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitHubRemoteGraph & { ok?: boolean }>(
    'git',
    `/api/github/repo/graph?owner=${encodeURIComponent(owner)}&name=${encodeURIComponent(name)}&limit=${limit}`,
    { timeoutMs: 120000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, graph: res.data ?? undefined };
}

/** 远端单笔提交详情与文件级红绿 Diff。 */
export async function fetchGitHubRepoCommit(
  owner: string,
  name: string,
  sha: string,
): Promise<{ ok: boolean; commit?: GitHubCommitDetail; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; commit?: GitHubCommitDetail }>(
    'git',
    `/api/github/repo/commit?owner=${encodeURIComponent(owner)}&name=${encodeURIComponent(name)}&sha=${encodeURIComponent(sha)}`,
    { timeoutMs: 60000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, commit: res.data?.commit };
}

/** PR 列表。同仓分支 vs Fork 看 `isCrossRepository`；源/目标是 `headRefName` / `baseRefName`。 */
export async function fetchGitHubPrs(
  owner: string,
  name: string,
  state: 'open' | 'closed' | 'all' = 'open',
  limit = 30,
): Promise<{ ok: boolean; prs?: GitHubPr[]; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; prs?: GitHubPr[] }>(
    'git',
    `/api/github/repo/prs?owner=${encodeURIComponent(owner)}&name=${encodeURIComponent(name)}&state=${state}&limit=${limit}`,
    { timeoutMs: 30000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, prs: res.data?.prs ?? [] };
}

export async function fetchGitHubPr(
  owner: string,
  name: string,
  number: number,
): Promise<{ ok: boolean; pr?: GitHubPr; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; pr?: GitHubPr }>(
    'git',
    `/api/github/repo/pr?owner=${encodeURIComponent(owner)}&name=${encodeURIComponent(name)}&number=${number}`,
    { timeoutMs: 30000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, pr: res.data?.pr };
}

export async function fetchGitHubIssues(
  owner: string,
  name: string,
  state: 'open' | 'closed' | 'all' = 'open',
  limit = 30,
): Promise<{ ok: boolean; issues?: GitHubIssue[]; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; issues?: GitHubIssue[] }>(
    'git',
    `/api/github/repo/issues?owner=${encodeURIComponent(owner)}&name=${encodeURIComponent(name)}&state=${state}&limit=${limit}`,
    { timeoutMs: 30000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, issues: res.data?.issues ?? [] };
}

export async function fetchGitHubIssue(
  owner: string,
  name: string,
  number: number,
): Promise<{ ok: boolean; issue?: GitHubIssue; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; issue?: GitHubIssue }>(
    'git',
    `/api/github/repo/issue?owner=${encodeURIComponent(owner)}&name=${encodeURIComponent(name)}&number=${number}`,
    { timeoutMs: 30000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, issue: res.data?.issue };
}

/** Star / 取消 Star（**写操作**，调用方必须先二次确认）。 */
export async function setGitHubStar(
  owner: string,
  name: string,
  on: boolean,
  confirmed = false,
): Promise<{ ok: boolean; starred?: boolean; code?: GitErrorCode; error?: string }> {
  if (!confirmed) return { ok: false, code: 'need-confirm', error: 'Star 是写操作，要先确认。' };
  const res = await requestBackend<{ ok?: boolean; starred?: boolean }>('git', '/api/github/repo/star', {
    method: 'POST',
    body: { owner, name, on, confirm: true },
    timeoutMs: 30000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, starred: res.data?.starred };
}

/**
 * Fork 到本人账号（**写操作**，调用方必须先二次确认）。
 *
 * 不自动克隆、不加 remote；Fork 完前端回到本人画布刷新。
 */
// ── Git Worktree（Office v2，对齐 console-git /api/worktree/{list,add,remove}）──

/** 列出仓库全部 worktree（含主工作树；第一项恒为主工作树）。 */
export async function fetchGitWorktrees(
  repo: string,
): Promise<{ ok: boolean; result?: GitWorktreeListResult; worktrees?: GitWorktree[]; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitWorktreeListResult & { ok?: boolean }>(
    'git',
    `/api/worktree/list?repo=${encodeURIComponent(repo)}`,
    { timeoutMs: 20000 },
  );
  if (!res.ok || res.data?.ok === false || !res.data) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data, worktrees: res.data.worktrees };
}

/**
 * 新建 worktree（`git worktree add -b <branch> <path> <fromSha|HEAD>`）。
 * ⚠️ 若 `result.attributionError` 非空，表示 Git 操作已成功但归因写入失败，UI 应显示警告。
 */
export async function addGitWorktree(
  params: {
    repo: string;
    path: string;
    branch: string;
    fromSha?: string | null;
    confirm: boolean;
    agentId: string;
    agentName: string;
  },
): Promise<{ ok: boolean; result?: GitWorktreeAddResult; code?: GitErrorCode; error?: string }> {
  if (!params.confirm) {
    return { ok: false, code: 'need-confirm', error: '创建 worktree 是写操作，要先确认。' };
  }
  const body: Record<string, unknown> = {
    repo: params.repo,
    path: params.path,
    branch: params.branch,
    confirm: params.confirm,
    agentId: params.agentId,
    agentName: params.agentName,
  };
  if (params.fromSha && params.fromSha.trim()) {
    body.fromSha = params.fromSha.trim();
  }
  const res = await requestBackend<GitWorktreeAddResult & { ok?: boolean }>('git', '/api/worktree/add', {
    method: 'POST',
    body,
    timeoutMs: 60000,
  });
  if (!res.ok || res.data?.ok === false || !res.data) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data };
}

/**
 * 移除 worktree（不删分支、不动主工作树）。
 * ⚠️ `force` 必须由调用方显式传入布尔值，永不默认设为 `true`。
 * ⚠️ 若 `result.attributionError` 非空，表示 Git 操作已成功但归因写入失败，UI 应显示警告。
 */
export async function removeGitWorktree(
  params: {
    repo: string;
    path: string;
    force: boolean;
    confirm: boolean;
    agentId: string;
    agentName: string;
  },
): Promise<{ ok: boolean; result?: GitWorktreeRemoveResult; code?: GitErrorCode; error?: string }> {
  if (!params.confirm) {
    return { ok: false, code: 'need-confirm', error: '移除 worktree 是写操作，要先确认。' };
  }
  const res = await requestBackend<GitWorktreeRemoveResult & { ok?: boolean }>('git', '/api/worktree/remove', {
    method: 'POST',
    body: {
      repo: params.repo,
      path: params.path,
      force: Boolean(params.force),
      confirm: params.confirm,
      agentId: params.agentId,
      agentName: params.agentName,
    },
    timeoutMs: 60000,
  });
  if (!res.ok || res.data?.ok === false || !res.data) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data };
}

export async function forkGitHubRepo(
  owner: string,
  name: string,
  confirmed = false,
): Promise<{ ok: boolean; output?: string; code?: GitErrorCode; error?: string }> {
  if (!confirmed) return { ok: false, code: 'need-confirm', error: 'Fork 是写操作，要先确认。' };
  const res = await requestBackend<{ ok?: boolean; output?: string }>('git', '/api/github/repo/fork', {
    method: 'POST',
    body: { owner, name, confirm: true },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, output: res.data?.output };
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

export const INITIAL_LOGS: LogEntry[] = [
  { seq: 1, ts: '20:00:00', service: 'control', level: 'INFO', message: 'UC 桌面端已就绪，正在探测本地控制面服务…' },
];

interface TauriEventListen {
  <T = unknown>(event: string, handler: (e: { payload: T }) => void): Promise<() => void>;
}

function getTauriEventListen(): TauriEventListen | null {
  const w = window as unknown as {
    __TAURI__?: { event?: { listen?: TauriEventListen } };
  };
  return w.__TAURI__?.event?.listen ?? null;
}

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
    memory: 19391,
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

// ── 数据库管理与库内历史快照 API ─────────────────────────────────────────────

export async function fetchDbOverview(): Promise<ProxyResponse<DbOverviewResponse>> {
  return requestBackend<DbOverviewResponse>('memory', '/db/overview', {
    withInternalToken: true,
    timeoutMs: 15000,
  });
}

export async function runDbMaintenance(
  action: DbMaintenanceAction,
  dbId?: string,
): Promise<ProxyResponse<DbMaintenanceResponse>> {
  return requestBackend<DbMaintenanceResponse>('memory', '/db/check', {
    method: 'POST',
    body: dbId ? { action, dbId } : { action },
    withInternalToken: true,
    timeoutMs: 60000,
  });
}

export async function fetchDbSnapshots(): Promise<ProxyResponse<DbSnapshotsResponse>> {
  return requestBackend<DbSnapshotsResponse>('memory', '/db/snapshots', {
    withInternalToken: true,
    timeoutMs: 10000,
  });
}

export async function createDbSnapshot(opts: {
  label?: string;
  scope?: 'core' | 'all';
  maxKeep?: number;
}): Promise<ProxyResponse<{ ok: boolean; snapshot?: DbSnapshotManifest; prunedSnapshotIds?: string[]; error?: string }>> {
  return requestBackend('memory', '/db/snapshots', {
    method: 'POST',
    body: {
      reason: 'manual',
      label: opts.label ?? '',
      scope: opts.scope ?? 'core',
      ...(opts.maxKeep && opts.maxKeep >= 1 ? { maxKeep: opts.maxKeep } : {}),
    },
    withInternalToken: true,
    timeoutMs: 60000,
  });
}

export async function restoreDbSnapshot(
  snapshotId: string,
  dbs?: string[],
): Promise<ProxyResponse<{ ok: boolean; snapshotId?: string; preRestoreSnapshotId?: string; restoredDbs?: string[]; error?: string }>> {
  return requestBackend('memory', '/db/snapshots/restore', {
    method: 'POST',
    body: {
      snapshotId,
      confirm: true,
      ...(dbs && dbs.length > 0 ? { dbs } : {}),
    },
    withInternalToken: true,
    timeoutMs: 60000,
  });
}

export async function deleteDbSnapshot(
  snapshotId: string,
): Promise<ProxyResponse<{ ok: boolean; deletedId?: string; freedBytes?: number; error?: string }>> {
  return requestBackend('memory', '/db/snapshots/delete', {
    method: 'POST',
    body: { snapshotId },
    withInternalToken: true,
    timeoutMs: 15000,
  });
}

export async function runDbCleanup(payload: DbCleanupPayload): Promise<ProxyResponse<DbCleanupResponse>> {
  return requestBackend<DbCleanupResponse>('memory', '/db/cleanup', {
    method: 'POST',
    body: payload,
    withInternalToken: true,
    timeoutMs: 60000,
  });
}

export async function fetchRecentItemHistory(
  limit = 50,
  action?: string,
): Promise<ProxyResponse<RecentHistoryResponse>> {
  const qs = new URLSearchParams({ limit: String(limit) });
  if (action) qs.set('action', action);
  return requestBackend<RecentHistoryResponse>('memory', `/db/history/recent?${qs.toString()}`, {
    withInternalToken: true,
    timeoutMs: 10000,
  });
}

export async function fetchItemHistory(
  itemId: number,
  domain: 'memory' | 'handover' = 'memory',
  limit = 30,
): Promise<ProxyResponse<ItemHistoryListResponse>> {
  const qs = new URLSearchParams({ domain, limit: String(limit) });
  return requestBackend<ItemHistoryListResponse>('memory', `/items/${itemId}/history?${qs.toString()}`, {
    withInternalToken: true,
    timeoutMs: 10000,
  });
}

// ── Office v2 API client（对齐 console-office/src/v2_http.rs）────────────────

export async function fetchOfficeV2Workspaces(): Promise<ProxyResponse<OfficeV2WorkspacesResponse>> {
  return requestBackend<OfficeV2WorkspacesResponse>('office', '/api/v2/workspaces', {
    withInternalToken: true,
  });
}

export async function registerOfficeV2Workspace(
  payload: OfficeV2RegisterWorkspaceRequest,
): Promise<ProxyResponse<OfficeV2RegisterWorkspaceResponse>> {
  return requestBackend<OfficeV2RegisterWorkspaceResponse>('office', '/api/v2/workspaces', {
    method: 'POST',
    body: payload,
    withInternalToken: true,
  });
}

export async function fetchOfficeV2Rooms(
  includeArchived = false,
): Promise<ProxyResponse<OfficeV2RoomsResponse>> {
  const qs = includeArchived ? '?include_archived=true' : '';
  return requestBackend<OfficeV2RoomsResponse>('office', `/api/v2/rooms${qs}`, {
    withInternalToken: true,
  });
}

/**
 * 归档房间（lobby 返 403 `OFFICE_LOBBY_PROTECTED`）。
 */
export async function archiveOfficeV2Room(
  roomId: string,
): Promise<ProxyResponse<{ ok: boolean; code?: string; message?: string }>> {
  return requestBackend('office', `/api/v2/rooms/${encodeURIComponent(roomId)}/archive`, {
    method: 'POST',
    withInternalToken: true,
  });
}

export async function fetchOfficeV2RoomMembers(
  roomId: string,
): Promise<ProxyResponse<OfficeV2RoomMembersResponse>> {
  return requestBackend<OfficeV2RoomMembersResponse>(
    'office',
    `/api/v2/rooms/${encodeURIComponent(roomId)}/members`,
    { withInternalToken: true },
  );
}

export async function upsertOfficeV2RoomMember(
  roomId: string,
  payload: OfficeV2UpsertMemberRequest,
): Promise<ProxyResponse<OfficeV2MemberResponse>> {
  return requestBackend<OfficeV2MemberResponse>(
    'office',
    `/api/v2/rooms/${encodeURIComponent(roomId)}/members`,
    {
      method: 'POST',
      body: payload,
      withInternalToken: true,
    },
  );
}

/**
 * 向控制面补登记已核验的本地真实宿主会话（路由：`POST /sessions`）。
 */
export async function registerControlSession(payload: {
  agentId: string;
  sessionId: string;
  workspace?: string;
  host?: string;
}): Promise<ProxyResponse<{ ok?: boolean; error?: string; message?: string }>> {
  return requestBackend<{ ok?: boolean; error?: string; message?: string }>('control', '/sessions', {
    method: 'POST',
    body: payload,
    withInternalToken: true,
  });
}

/**
 * 原子“首次入房 + CAS 绑定会话”（路由：`POST /api/v2/rooms/:id/members/:agent_id/bind`）。
 * 新成员入房与绑定要么一起成功、要么都不发生（失败不留成员记录）；
 * 已存在成员保留原 `kind`/`wake_mode`（静音仍是静音），只在 CAS 守卫匹配时更换会话。
 */
export async function bindOfficeV2RoomMember(
  roomId: string,
  agentId: string,
  payload: {
    kind: OfficeV2MemberKind;
    wake_mode?: OfficeV2WakeMode;
    expected_old_session?: string;
    new_session_id: string;
  },
): Promise<ProxyResponse<OfficeV2MemberResponse>> {
  return requestBackend<OfficeV2MemberResponse>(
    'office',
    `/api/v2/rooms/${encodeURIComponent(roomId)}/members/${encodeURIComponent(agentId)}/bind`,
    {
      method: 'POST',
      body: payload,
      withInternalToken: true,
    },
  );
}

/**
 * 移除房间成员（路由：`DELETE /api/v2/rooms/:id/members/:agent_id`）。
 * 按房间与 `agent_id` 移除对应成员槽位。
 */
export async function removeOfficeV2RoomMember(
  roomId: string,
  agentId: string,
): Promise<ProxyResponse<{ ok: boolean; code?: string; message?: string }>> {
  return requestBackend(
    'office',
    `/api/v2/rooms/${encodeURIComponent(roomId)}/members/${encodeURIComponent(agentId)}`,
    {
      method: 'DELETE',
      withInternalToken: true,
    },
  );
}

/**
 * 会话交接 CAS 流程：`action` 为 `'begin' | 'finish' | 'cancel' | 'recover'`。
 * 注：后端 HTTP action 字符串为 `'recover'`（不是 `'recover_stale_handover'`）。
 */
export async function officeV2RoomHandover(
  roomId: string,
  payload: OfficeV2HandoverRequest,
): Promise<ProxyResponse<OfficeV2HandoverResponse>> {
  return requestBackend<OfficeV2HandoverResponse>(
    'office',
    `/api/v2/rooms/${encodeURIComponent(roomId)}/handover`,
    {
      method: 'POST',
      body: payload,
      withInternalToken: true,
    },
  );
}

export async function fetchOfficeV2RoomMessages(
  roomId: string,
  query?: OfficeV2MessagesPageQuery,
): Promise<ProxyResponse<OfficeV2MessagesPageResponse>> {
  const qs = new URLSearchParams();
  if (query?.after_cursor !== undefined) qs.set('after_cursor', String(query.after_cursor));
  if (query?.before_cursor !== undefined) qs.set('before_cursor', String(query.before_cursor));
  if (query?.limit !== undefined) qs.set('limit', String(query.limit));
  const suffix = qs.toString() ? `?${qs.toString()}` : '';
  return requestBackend<OfficeV2MessagesPageResponse>(
    'office',
    `/api/v2/rooms/${encodeURIComponent(roomId)}/messages${suffix}`,
    { withInternalToken: true },
  );
}

export async function sendOfficeV2RoomMessage(
  roomId: string,
  payload: OfficeV2SendMessageRequest,
): Promise<ProxyResponse<OfficeV2SendMessageResponse>> {
  return requestBackend<OfficeV2SendMessageResponse>(
    'office',
    `/api/v2/rooms/${encodeURIComponent(roomId)}/messages`,
    {
      method: 'POST',
      body: payload,
      withInternalToken: true,
    },
  );
}

export async function markOfficeV2RoomRead(
  roomId: string,
  payload: OfficeV2MarkReadRequest,
): Promise<ProxyResponse<OfficeV2MarkReadResponse>> {
  return requestBackend<OfficeV2MarkReadResponse>(
    'office',
    `/api/v2/rooms/${encodeURIComponent(roomId)}/read`,
    {
      method: 'POST',
      body: payload,
      withInternalToken: true,
    },
  );
}

export async function fetchOfficeV2Message(
  msgId: string,
): Promise<ProxyResponse<OfficeV2MessageResponse>> {
  return requestBackend<OfficeV2MessageResponse>(
    'office',
    `/api/v2/messages/${encodeURIComponent(msgId)}`,
    { withInternalToken: true },
  );
}

export async function fetchOfficeV2MessageDeliveries(
  msgId: string,
): Promise<ProxyResponse<OfficeV2DeliveriesResponse>> {
  return requestBackend<OfficeV2DeliveriesResponse>(
    'office',
    `/api/v2/messages/${encodeURIComponent(msgId)}/deliveries`,
    { withInternalToken: true },
  );
}

export async function recheckOfficeV2Delivery(
  deliveryId: string,
): Promise<ProxyResponse<{ ok: boolean; changed?: boolean; delivery?: import('./types').OfficeV2Delivery }>> {
  return requestBackend(
    'office',
    `/api/v2/deliveries/${encodeURIComponent(deliveryId)}/recheck`,
    {
      method: 'POST',
      withInternalToken: true,
    },
  );
}

export async function fetchOfficeV2ArchiveMessages(
  query?: OfficeV2ArchiveMessagesQuery,
): Promise<ProxyResponse<OfficeV2ArchiveMessagesResponse>> {
  const qs = new URLSearchParams();
  if (query?.seq !== undefined) qs.set('seq', String(query.seq));
  if (query?.msg_id !== undefined) qs.set('msg_id', query.msg_id);
  if (query?.after_seq !== undefined) qs.set('after_seq', String(query.after_seq));
  if (query?.limit !== undefined) qs.set('limit', String(query.limit));
  const suffix = qs.toString() ? `?${qs.toString()}` : '';
  return requestBackend<OfficeV2ArchiveMessagesResponse>(
    'office',
    `/api/v2/archive/messages${suffix}`,
    { withInternalToken: true },
  );
}

/**

 * 申请短期 SSE 票据（`POST /api/v2/events/ticket`，通过 `x-console-internal` 鉴权）。
 * 绝不要把长期内部 token 放进 EventSource URL；拿不到票据时调用方应降级到无票据 URL 或 4s 轮询。
 */
export async function fetchOfficeV2EventsTicket(): Promise<ProxyResponse<OfficeV2EventsTicketResponse>> {
  return requestBackend<OfficeV2EventsTicketResponse>('office', '/api/v2/events/ticket', {
    method: 'POST',
    withInternalToken: true,
  });
}

/**
 * 拼出 Office v2 SSE 事件流 URL。
 * 浏览器预览模式走 `/proxy/office/api/v2/events`；直连本机时可传 `officePort`。
 * 若传入短期 `ticket`，附加 `?ticket=...`；切勿传入长期内部 token。
 */
export function getOfficeV2EventsUrl(officePort?: number, ticket?: string): string {
  const base = officePort && officePort > 0
    ? `http://127.0.0.1:${officePort}/api/v2/events`
    : '/proxy/office/api/v2/events';
  const cleanTicket = ticket?.trim();
  return cleanTicket ? `${base}?ticket=${encodeURIComponent(cleanTicket)}` : base;
}

const OFFICE_V2_SSE_EVENT_NAMES: OfficeV2Event['type'][] = [
  'message_created',
  'delivery_updated',
  'member_slot_updated',
  'room_updated',
  'lagged',
];

/**
 * 订阅 Office v2 SSE 事件流（`GET /api/v2/events`）。
 * 返回取消订阅函数。注意：浏览器 `EventSource` 无法携带自定义鉴权头；
 * 若后端启用了 `X-Office-UI` / `X-Console-Internal` 校验，可先调用 `fetchOfficeV2EventsTicket()` 获取短期票据并通过 `opts.ticket` 传入；无票据时降级到无票据 URL 或 4s 轮询。
 */
export function subscribeOfficeV2Events(
  onEvent: (event: OfficeV2Event) => void,
  opts?: {
    officePort?: number;
    ticket?: string;
    url?: string;
    onError?: (err: Event) => void;
    onOpen?: () => void;
  },
): () => void {
  const url = opts?.url ?? getOfficeV2EventsUrl(opts?.officePort, opts?.ticket);
  const es = new EventSource(url);
  if (opts?.onOpen) {
    es.onopen = () => opts.onOpen?.();
  }
  if (opts?.onError) {
    es.onerror = (err) => opts.onError?.(err);
  }
  const handle = (raw: MessageEvent<string>) => {
    try {
      const parsed = JSON.parse(raw.data) as OfficeV2Event;
      onEvent(parsed);
    } catch {
      // ignore malformed event payload
    }
  };
  for (const name of OFFICE_V2_SSE_EVENT_NAMES) {
    es.addEventListener(name, handle as EventListener);
  }
  return () => {
    for (const name of OFFICE_V2_SSE_EVENT_NAMES) {
      es.removeEventListener(name, handle as EventListener);
    }
    es.close();
  };
}

export async function restoreItemHistory(
  itemId: number,
  payload: {
    historyId: number;
    expectedVersion?: number;
    restoreMergedSources?: boolean;
    reason?: string;
    domain?: 'memory' | 'handover';
  },
): Promise<ProxyResponse<ItemHistoryRestoreResponse>> {
  return requestBackend<ItemHistoryRestoreResponse>('memory', `/items/${itemId}/history/restore`, {
    method: 'POST',
    body: payload,
    withInternalToken: true,
    timeoutMs: 15000,
  });
}
