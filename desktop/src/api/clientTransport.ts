import type {
  ServiceId,
} from './types';
import { getTauriInvoke } from '../utils/tauriGlobal';
export { getTauriInvoke };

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
