import pkg from '../../package.json';

export const APP_VERSION: string = typeof pkg.version === 'string' ? pkg.version : '0.2.1';
const DEFAULT_RELEASE_REPO = 'hyr980/unified-console-public';
const ALLOWED_RELEASE_REPOS = new Set<string>([DEFAULT_RELEASE_REPO]);
const CACHE_KEY = 'uc.update.cache.v2';
const IGNORED_VER_KEY = 'uc.update.ignoredVersion.v1';
const REPO_OVERRIDE_KEY = 'uc.update.repo.v1';
const MIRROR_PREFIX_KEY = 'uc.update.mirrorPrefix.v1';
const CACHE_TTL_MS = 6 * 60 * 60 * 1000; // 6 小时缓存，避免触发 GitHub 匿名 API 限流
const EXCLUDED_ASSET_RE = /\.(sha256|sha512|md5|sig|asc|txt)$/i;
const SHA256_HEX_RE = /^[a-fA-F0-9]{64}$/;

export interface ReleaseAssetInfo {
  name: string;
  downloadUrl: string;
  size: number;
  sha256?: string;
  sha256Url?: string;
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
    if (custom && ALLOWED_RELEASE_REPOS.has(custom)) return custom;
  } catch {
    // ignore
  }
  return DEFAULT_RELEASE_REPO;
}

function normalizeMirrorPrefix(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed.startsWith('https://') || !trimmed.endsWith('/')) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== 'https:') return null;
    if (parsed.username || parsed.password || parsed.search || parsed.hash) return null;
    const host = parsed.hostname.toLowerCase();
    if (!host || !host.includes('.') || host === 'localhost' || !/^[a-z0-9.-]+$/.test(host)) {
      return null;
    }
    return `${parsed.origin}${parsed.pathname}`;
  } catch {
    return null;
  }
}

export function applyDownloadMirror(url: string): string {
  if (!url.startsWith('https://')) return url;
  try {
    const raw = localStorage.getItem(MIRROR_PREFIX_KEY);
    const prefix = raw ? normalizeMirrorPrefix(raw) : null;
    if (prefix) {
      return `${prefix}${url}`;
    }
  } catch {
    // ignore
  }
  return url;
}

function extractSha256FromDigest(raw: unknown): string | undefined {
  if (typeof raw !== 'string') return undefined;
  const cleaned = raw.trim().replace(/^sha256:/i, '');
  return SHA256_HEX_RE.test(cleaned) ? cleaned.toLowerCase() : undefined;
}

function parseSha256File(text: string): string | undefined {
  const match = text.trim().match(/^([a-fA-F0-9]{64})(?:\s|$)/);
  return match ? match[1].toLowerCase() : undefined;
}

function isOfficialAssetUrl(raw: string): boolean {
  try {
    const url = new URL(raw);
    return url.origin === 'https://github.com' && !url.username && !url.password &&
      url.pathname.startsWith(`/${DEFAULT_RELEASE_REPO}/releases/download/`);
  } catch {
    return false;
  }
}

async function fetchExpectedSha256(sha256Url: string): Promise<string | undefined> {
  if (!isOfficialAssetUrl(sha256Url)) return undefined;
  try {
    // The comparison digest must come from the official release, never the mirror.
    const res = await fetch(sha256Url, {
      signal: AbortSignal.timeout(5000),
    });
    if (!res.ok) return undefined;
    const text = await res.text();
    return parseSha256File(text);
  } catch {
    return undefined;
  }
}

function pickInstallerAsset(assets: unknown[]): ReleaseAssetInfo | null {
  const list = assets
    .filter((a): a is Record<string, unknown> => Boolean(a && typeof a === 'object'))
    .map((a) => ({
      name: String(a.name || ''),
      downloadUrl: String(a.browser_download_url || ''),
      size: Number(a.size || 0),
      sha256: extractSha256FromDigest(a.digest),
    }))
    .filter((a) => a.name && isOfficialAssetUrl(a.downloadUrl));

  const installers = list.filter((a) => {
    const lower = a.name.toLowerCase();
    return !EXCLUDED_ASSET_RE.test(lower) && !lower.includes('checksum');
  });

  const ua = typeof navigator !== 'undefined' ? navigator.userAgent.toLowerCase() : 'windows';
  const preferExts = ua.includes('mac')
    ? ['.dmg', '.pkg', '.zip']
    : ua.includes('linux')
      ? ['.appimage', '.deb', '.tar.gz']
      : ['.exe', '.msi', '.zip'];

  let picked: (typeof list)[number] | undefined;
  for (const ext of preferExts) {
    picked = installers.find((a) => a.name.toLowerCase().endsWith(ext));
    if (picked) break;
  }
  if (!picked) return null;

  const pickedLower = picked.name.toLowerCase();
  const baseLower = pickedLower.replace(/\.[^.]+$/, '');
  const checksumAsset = list.find((a) => {
    const lower = a.name.toLowerCase();
    return lower === `${pickedLower}.sha256` || lower === `${baseLower}.sha256`;
  });

  return {
    name: picked.name,
    downloadUrl: picked.downloadUrl,
    size: picked.size,
    ...(picked.sha256 ? { sha256: picked.sha256 } : {}),
    ...(checksumAsset ? { sha256Url: checksumAsset.downloadUrl } : {}),
  };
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
  const asset = pickInstallerAsset(Array.isArray(data.assets) ? data.assets : []);
  if (asset && !asset.sha256 && asset.sha256Url) {
    const fetched = await fetchExpectedSha256(asset.sha256Url);
    if (fetched) asset.sha256 = fetched;
  }
  const info: AppUpdateInfo = {
    currentVersion: APP_VERSION,
    latestVersion,
    hasUpdate: isNewerVersion(latestVersion, APP_VERSION),
    releaseUrl: String(data.html_url || `https://github.com/${repo}/releases`),
    publishedAt: String(data.published_at || ''),
    notes: String(data.body || '').trim(),
    asset,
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
  if (!isOfficialAssetUrl(asset.downloadUrl)) throw new Error('安装包来源不是官方发布页');
  const downloadUrl = applyDownloadMirror(asset.downloadUrl);
  const expectedSha256 =
    asset.sha256 || (asset.sha256Url ? await fetchExpectedSha256(asset.sha256Url) : undefined);
  if (!expectedSha256 || !SHA256_HEX_RE.test(expectedSha256)) {
    throw new Error('缺少可信 SHA-256 校验值，请通过官方发布页手动下载');
  }
  const localPath = await tauri.invoke<string>('download_update_installer', {
    url: downloadUrl,
    fileName: asset.name,
    expectedSha256,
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
