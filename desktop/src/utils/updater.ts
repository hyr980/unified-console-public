import pkg from '../../package.json';

export const APP_VERSION: string = typeof pkg.version === 'string' ? pkg.version : '0.2.0';
const DEFAULT_RELEASE_REPO = 'hyr980/unified-console-public';
const CACHE_KEY = 'uc.update.cache.v1';
const IGNORED_VER_KEY = 'uc.update.ignoredVersion.v1';
const REPO_OVERRIDE_KEY = 'uc.update.repo.v1';
const MIRROR_PREFIX_KEY = 'uc.update.mirrorPrefix.v1';
const CACHE_TTL_MS = 6 * 60 * 60 * 1000; // 6 小时缓存，避免触发 GitHub 匿名 API 限流

export interface ReleaseAssetInfo {
  name: string;
  downloadUrl: string;
  size: number;
}

export interface AppUpdateInfo {
  currentVersion: string;
  latestVersion: string;
  hasUpdate: boolean;
  releaseUrl: string;
  publishedAt: string;
  notes: string;
  asset: ReleaseAssetInfo | null;
  checkedAt: number;
}

function normalizeVersion(v: string): [number, number, number, string] {
  const cleaned = v.trim().replace(/^v/i, '');
  const [core, pre = ''] = cleaned.split('-', 2);
  const parts = core.split('.').map((n) => {
    const parsed = Number.parseInt(n, 10);
    return Number.isFinite(parsed) ? parsed : 0;
  });
  return [parts[0] ?? 0, parts[1] ?? 0, parts[2] ?? 0, pre];
}

export function isNewerVersion(latest: string, current: string): boolean {
  const [a1, a2, a3, aPre] = normalizeVersion(latest);
  const [b1, b2, b3, bPre] = normalizeVersion(current);
  if (a1 !== b1) return a1 > b1;
  if (a2 !== b2) return a2 > b2;
  if (a3 !== b3) return a3 > b3;
  // 同版本号下正式版 > 预发布版
  if (!aPre && bPre) return true;
  if (aPre && !bPre) return false;
  return aPre > bPre;
}

export function getIgnoredUpdateVersion(): string {
  try {
    return localStorage.getItem(IGNORED_VER_KEY) || '';
  } catch {
    return '';
  }
}

export function setIgnoredUpdateVersion(version: string): void {
  try {
    if (version) localStorage.setItem(IGNORED_VER_KEY, version);
    else localStorage.removeItem(IGNORED_VER_KEY);
  } catch {
    // ignore storage errors
  }
}

function getReleaseRepo(): string {
  try {
    const custom = localStorage.getItem(REPO_OVERRIDE_KEY)?.trim();
    if (custom && /^[a-zA-Z0-9_.-]+\/[a-zA-Z0-9_.-]+$/.test(custom)) return custom;
  } catch {
    // ignore
  }
  return DEFAULT_RELEASE_REPO;
}

export function applyDownloadMirror(url: string): string {
  try {
    const prefix = localStorage.getItem(MIRROR_PREFIX_KEY)?.trim();
    if (prefix && prefix.startsWith('https://')) {
      return `${prefix.replace(/\/+$/, '')}/${url}`;
    }
  } catch {
    // ignore
  }
  return url;
}

function pickInstallerAsset(assets: unknown[]): ReleaseAssetInfo | null {
  const list = assets
    .filter((a): a is Record<string, unknown> => Boolean(a && typeof a === 'object'))
    .map((a) => ({
      name: String(a.name || ''),
      downloadUrl: String(a.browser_download_url || ''),
      size: Number(a.size || 0),
    }))
    .filter((a) => a.name && a.downloadUrl.startsWith('https://'));

  const ua = typeof navigator !== 'undefined' ? navigator.userAgent.toLowerCase() : 'windows';
  const preferExts = ua.includes('mac')
    ? ['.dmg', '.pkg', '.zip']
    : ua.includes('linux')
      ? ['.appimage', '.deb', '.tar.gz']
      : ['.exe', '.msi', '.zip'];

  for (const ext of preferExts) {
    const found = list.find((a) => a.name.toLowerCase().endsWith(ext) && !a.name.toLowerCase().endsWith('.sha256'));
    if (found) return found;
  }
  return list[0] ?? null;
}

function readCachedUpdate(): AppUpdateInfo | null {
  try {
    const raw = localStorage.getItem(CACHE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as AppUpdateInfo;
    if (!parsed || typeof parsed.checkedAt !== 'number') return null;
    if (Date.now() - parsed.checkedAt > CACHE_TTL_MS) return null;
    // 若本地应用已升级到新版，重新算 hasUpdate
    return {
      ...parsed,
      currentVersion: APP_VERSION,
      hasUpdate: isNewerVersion(parsed.latestVersion, APP_VERSION),
    };
  } catch {
    return null;
  }
}

function writeCachedUpdate(info: AppUpdateInfo): void {
  try {
    localStorage.setItem(CACHE_KEY, JSON.stringify(info));
  } catch {
    // ignore
  }
}

export async function checkAppUpdate(force = false): Promise<AppUpdateInfo | null> {
  if (!force) {
    const cached = readCachedUpdate();
    if (cached) return cached;
  }
  const repo = getReleaseRepo();
  const res = await fetch(`https://api.github.com/repos/${repo}/releases/latest`, {
    headers: { Accept: 'application/vnd.github+json' },
    signal: AbortSignal.timeout(8000),
  });
  if (!res.ok) {
    if (res.status === 404) {
      // 仓库尚无正式 Release
      const empty: AppUpdateInfo = {
        currentVersion: APP_VERSION,
        latestVersion: APP_VERSION,
        hasUpdate: false,
        releaseUrl: `https://github.com/${repo}/releases`,
        publishedAt: '',
        notes: '',
        asset: null,
        checkedAt: Date.now(),
      };
      writeCachedUpdate(empty);
      return empty;
    }
    throw new Error(`GitHub Releases 接口返回 ${res.status}`);
  }
  const data = (await res.json()) as Record<string, unknown>;
  const tagName = String(data.tag_name || '').trim();
  const latestVersion = tagName.replace(/^v/i, '') || APP_VERSION;
  const info: AppUpdateInfo = {
    currentVersion: APP_VERSION,
    latestVersion,
    hasUpdate: isNewerVersion(latestVersion, APP_VERSION),
    releaseUrl: String(data.html_url || `https://github.com/${repo}/releases`),
    publishedAt: String(data.published_at || ''),
    notes: String(data.body || '').trim(),
    asset: pickInstallerAsset(Array.isArray(data.assets) ? data.assets : []),
    checkedAt: Date.now(),
  };
  writeCachedUpdate(info);
  return info;
}

export function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && Boolean((window as unknown as Record<string, unknown>).__TAURI_INTERNALS__);
}

export async function downloadAndInstallUpdate(asset: ReleaseAssetInfo): Promise<void> {
  const tauri = (window as unknown as {
    __TAURI_INTERNALS__?: { invoke: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T> };
  }).__TAURI_INTERNALS__;
  if (!tauri?.invoke) {
    throw new Error('当前非桌面端运行时，请直接打开 GitHub 页面下载');
  }
  const downloadUrl = applyDownloadMirror(asset.downloadUrl);
  const localPath = await tauri.invoke<string>('download_update_installer', {
    url: downloadUrl,
    fileName: asset.name,
  });
  await tauri.invoke<void>('install_update_and_quit', {
    installerPath: localPath,
  });
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '';
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  if (bytes >= 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${bytes} B`;
}
