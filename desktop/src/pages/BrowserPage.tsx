import { type FormEvent, useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import {
  ArrowLeft,
  ArrowRight,
  Download,
  ExternalLink,
  FolderOpen,
  Globe,
  History,
  RotateCw,
  Shield,
  Sparkles,
  Trash2,
} from 'lucide-react';
import { openExternalUrl } from '../api/client';
import type { BrowserDownloadEntry, BrowserHistoryEntry, BrowserRect, BrowserStateDto } from '../api/types';
import { usePresence } from '../hooks/usePresence';
import { collectNativeOverlays, overlaySignature } from '../utils/nativeOverlays';
import {
  INITIAL_BROWSER_NAV_SYNC_STATE,
  exitAddressBarEdit,
  reconcileBrowserState,
  resolveExternalOpenUrl,
} from './browserUrlSync';

interface BrowserPageProps {
  active: boolean;
  navCollapsed: boolean;
  overlayBlocked: boolean;
  onNotify: (msg: string) => void;
}

interface ProxyPrefs {
  enabled: boolean;
  url: string;
}

interface ConfirmPair {
  connector: string;
  summary: string;
}

interface ConfirmPolicy {
  enabled: boolean;
  allowlist: ConfirmPair[];
}

const EMPTY_CONFIRM_POLICY: ConfirmPolicy = { enabled: false, allowlist: [] };

interface TauriInvoke {
  <T = unknown>(cmd: string, args?: Record<string, unknown>): Promise<T>;
}

const GEMINI_URL = 'https://gemini.google.com';
const PROXY_STORAGE_KEY = 'uc.browser.proxy.v1';
const DEFAULT_PROXY_URL = 'http://127.0.0.1:7897';

function isTauriDesktop(): boolean {
  if (typeof window === 'undefined') return false;
  return Boolean((window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function getBrowserInvoke(): TauriInvoke | null {
  if (!isTauriDesktop()) return null;
  const w = window as unknown as {
    __TAURI_INTERNALS__?: { invoke?: TauriInvoke };
    __TAURI__?: { core?: { invoke?: TauriInvoke } };
  };
  return w.__TAURI_INTERNALS__?.invoke ?? w.__TAURI__?.core?.invoke ?? null;
}

function normalizeUrl(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (/^https?:\/\//i.test(trimmed)) return trimmed;
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed)) return null;
  return `https://${trimmed}`;
}

function loadProxyPrefs(): ProxyPrefs {
  try {
    const raw = window.localStorage.getItem(PROXY_STORAGE_KEY);
    if (!raw) return { enabled: false, url: DEFAULT_PROXY_URL };
    const parsed = JSON.parse(raw) as Partial<ProxyPrefs>;
    return {
      enabled: Boolean(parsed.enabled),
      url: typeof parsed.url === 'string' && parsed.url.trim() ? parsed.url.trim() : DEFAULT_PROXY_URL,
    };
  } catch {
    return { enabled: false, url: DEFAULT_PROXY_URL };
  }
}

function saveProxyPrefs(prefs: ProxyPrefs): void {
  try {
    window.localStorage.setItem(PROXY_STORAGE_KEY, JSON.stringify(prefs));
  } catch {
    // ignore storage quota errors
  }
}

function formatHistoryTime(raw: string | number): string {
  const d = new Date(raw);
  if (Number.isNaN(d.getTime())) return String(raw);
  const hh = String(d.getHours()).padStart(2, '0');
  const mm = String(d.getMinutes()).padStart(2, '0');
  return `${d.getMonth() + 1}/${d.getDate()} ${hh}:${mm}`;
}

function isValidProxyUrl(raw: string): boolean {
  try {
    const u = new URL(raw.trim());
    return (u.protocol === 'http:' || u.protocol === 'socks5:') && Boolean(u.hostname);
  } catch {
    return false;
  }
}

function readHost(url: string): string {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
}

export function BrowserPage({ active, navCollapsed, overlayBlocked, onNotify }: BrowserPageProps) {
  const desktopAvailable = isTauriDesktop();
  const nativePopupCutout = desktopAvailable && /Windows/i.test(navigator.userAgent);
  const [navState, setNavState] = useState(INITIAL_BROWSER_NAV_SYNC_STATE);
  const { active: browserActive, urlKind, inputUrl, canGoBack, canGoForward, loading } = navState;
  const externalOpenUrl = resolveExternalOpenUrl(navState);
  const addressPlaceholder =
    urlKind === 'unknown'
      ? '当前页面来源未知'
      : urlKind === 'non_http'
        ? '非 HTTP 页面（无网页地址）'
        : '输入网址';

  const [historyOpen, setHistoryOpen] = useState(false);
  const [historyItems, setHistoryItems] = useState<BrowserHistoryEntry[]>([]);
  const [historyLoading, setHistoryLoading] = useState(false);

  const [downloadsOpen, setDownloadsOpen] = useState(false);
  const [downloadItems, setDownloadItems] = useState<BrowserDownloadEntry[]>([]);
  const [downloadsUnread, setDownloadsUnread] = useState(false);

  const [wakeMode, setWakeMode] = useState<'email'|'bridge'>('email');
  const [wakeModeBusy, setWakeModeBusy] = useState(false);
  useEffect(() => {
    if (!active) return;
    const invoke = getBrowserInvoke();
    if (!invoke) return;
    let alive = true;
    void invoke<'email'|'bridge'>('gemini_wake_mode_get').then(v => {
      if (alive) setWakeMode(v === 'bridge' ? 'bridge' : 'email');
    }).catch(() => {});
    return () => { alive = false; };
  }, [active]);
  async function switchWakeMode() {
    const invoke = getBrowserInvoke();
    if (!invoke || wakeModeBusy) return;
    setWakeModeBusy(true);
    try {
      const v = await invoke<'email'|'bridge'>('gemini_wake_mode_set', { mode: wakeMode === 'email' ? 'bridge' : 'email' });
      setWakeMode(v);
    } catch (e) { onNotify('切换唤醒方式失败：' + String(e)); }
    finally { setWakeModeBusy(false); }
  }

  const [confirmOpen, setConfirmOpen] = useState(false);
  const [confirmPolicy, setConfirmPolicy] = useState<ConfirmPolicy>(EMPTY_CONFIRM_POLICY);
  const [confirmDraft, setConfirmDraft] = useState<ConfirmPolicy>(EMPTY_CONFIRM_POLICY);
  const [confirmActions, setConfirmActions] = useState<string[]>([]);
  const [confirmConnector, setConfirmConnector] = useState('');
  const [confirmAction, setConfirmAction] = useState('');
  const [confirmBusy, setConfirmBusy] = useState(false);
  const [confirmReady, setConfirmReady] = useState(false);

  const loadConfirmPolicy = useCallback(async () => {
    const invoke = getBrowserInvoke();
    if (!invoke) return;
    setConfirmBusy(true);
    try {
      const v = await invoke<{ policy: ConfirmPolicy; safeActions: string[] }>('gemini_auto_allow_get');
      setConfirmReady(true);
      setConfirmPolicy(v.policy);
      setConfirmDraft(v.policy);
      setConfirmActions(v.safeActions);
      setConfirmConnector('');
      setConfirmAction('');
    } catch (e) {
      setConfirmReady(false);
      setConfirmPolicy(EMPTY_CONFIRM_POLICY);
      setConfirmDraft(EMPTY_CONFIRM_POLICY);
      setConfirmActions([]);
      onNotify('读取自动允许配置失败：' + String(e));
    } finally { setConfirmBusy(false); }
  }, [onNotify]);
  useEffect(() => {
    if (active && desktopAvailable) void loadConfirmPolicy();
  }, [active, desktopAvailable, loadConfirmPolicy]);
  async function saveConfirmPolicy() {
    const invoke = getBrowserInvoke();
    if (!invoke || confirmBusy || !confirmReady) return;
    setConfirmBusy(true);
    try {
      const v = await invoke<ConfirmPolicy>('gemini_auto_allow_set', { policy: confirmDraft });
      setConfirmPolicy(v);
      setConfirmDraft(v);
      setConfirmOpen(false);
    } catch (e) { onNotify('保存自动允许配置失败：' + String(e)); }
    finally { setConfirmBusy(false); }
  }
  function addConfirmPair() {
    const connector = confirmConnector.trim();
    if (!connector || !confirmActions.includes(confirmAction) ||
        confirmDraft.allowlist.length >= 32 ||
        confirmDraft.allowlist.some(p => p.connector === connector && p.summary === confirmAction)) return;
    setConfirmDraft(p => ({ ...p, allowlist: [...p.allowlist, { connector, summary: confirmAction }] }));
    setConfirmConnector('');
    setConfirmAction('');
  }

  const [proxyOpen, setProxyOpen] = useState(false);
  const [proxyPrefs, setProxyPrefs] = useState<ProxyPrefs>(() => loadProxyPrefs());
  const [proxyDraftUrl, setProxyDraftUrl] = useState<string>(() => loadProxyPrefs().url);
  const [proxyBusy, setProxyBusy] = useState(false);
  const [enterTick, setEnterTick] = useState(0);

  const viewportRef = useRef<HTMLDivElement | null>(null);
  const toolbarRef = useRef<HTMLDivElement | null>(null);
  const popupPanelRef = useRef<HTMLDivElement | null>(null);
  const addressInputRef = useRef<HTMLInputElement | null>(null);
  const rafRef = useRef<number | null>(null);
  const lastBoundsSigRef = useRef<string>('');

  const historyPresence = usePresence(historyOpen, 145);
  const downloadsPresence = usePresence(downloadsOpen, 145);
  const proxyPresence = usePresence(proxyOpen, 145);
  const confirmPresence = usePresence(confirmOpen, 145);

  // Windows has one native cutout. Switch panels atomically, without keeping
  // the outgoing panel mounted over a different rectangle during its exit.
  const nativePanel = !nativePopupCutout ? null :
    historyOpen ? 'history' : downloadsOpen ? 'downloads' : proxyOpen ? 'proxy' : confirmOpen ? 'confirm' : null;
  const popupClass = nativePopupCutout
    ? 'glass-island-strong browser-native-popover'
    : 'glass-island-strong uc-menu-pop';
  const popupBackground = nativePopupCutout
    ? 'color-mix(in srgb, var(--bg-canvas) 94%, var(--text-primary))'
    : undefined;
  const occluded = !active || overlayBlocked || (!nativePopupCutout &&
    (historyPresence.present || downloadsPresence.present || proxyPresence.present || confirmPresence.present));
  const occludedRef = useRef(occluded);
  occludedRef.current = occluded;
  const browserActiveRef = useRef(browserActive);
  browserActiveRef.current = browserActive;

  const measureBounds = useCallback((): BrowserRect => {
    const el = viewportRef.current;
    if (!el) return { x: 0, y: 0, width: 0, height: 0 };
    const r = el.getBoundingClientRect();
    return {
      x: r.left,
      y: r.top,
      width: Math.max(0, r.width),
      height: Math.max(0, r.height),
    };
  }, []);

  const syncBounds = useCallback(async (force = false) => {
    const invoke = getBrowserInvoke();
    if (!invoke || !browserActive) return;
    const el = viewportRef.current;
    if (!el) return;
    const r = el.getBoundingClientRect();
    const bounds: BrowserRect = {
      x: r.left,
      y: r.top,
      width: Math.max(0, r.width),
      height: Math.max(0, r.height),
    };
    if (bounds.width <= 0 || bounds.height <= 0) return;
    const overlays = nativePopupCutout
      ? collectNativeOverlays(r, [popupPanelRef.current])
      : [];
    const sig = overlaySignature(bounds, overlays);
    if (!force && lastBoundsSigRef.current === sig) return;
    lastBoundsSigRef.current = sig;
    try {
      await invoke('browser_set_bounds', { bounds, overlays });
    } catch {
      // backend may not be mounted yet in preview
    }
  }, [browserActive, nativePopupCutout]);

  const setNativeVisible = useCallback(async (visible: boolean) => {
    if (!visible) lastBoundsSigRef.current = '';
    const invoke = getBrowserInvoke();
    if (!invoke) return;
    try {
      await invoke('browser_set_visible', { visible });
    } catch {
      // ignore missing command in preview
    }
  }, []);

  const loadHistory = useCallback(async () => {
    const invoke = getBrowserInvoke();
    if (!invoke) {
      setHistoryItems([]);
      return;
    }
    setHistoryLoading(true);
    try {
      const list = await invoke<BrowserHistoryEntry[]>('browser_history_list');
      setHistoryItems(Array.isArray(list) ? list : []);
    } catch {
      setHistoryItems([]);
    } finally {
      setHistoryLoading(false);
    }
  }, []);

  const clearHistory = useCallback(async () => {
    const invoke = getBrowserInvoke();
    if (!invoke) return;
    try {
      await invoke('browser_history_clear');
      setHistoryItems([]);
      onNotify('已清空浏览记录');
    } catch (e) {
      onNotify(`清空失败：${e instanceof Error ? e.message : String(e)}`);
    }
  }, [onNotify]);

  const loadDownloads = useCallback(async () => {
    const invoke = getBrowserInvoke();
    if (!invoke) {
      setDownloadItems([]);
      return;
    }
    try {
      const list = await invoke<BrowserDownloadEntry[]>('browser_downloads_list');
      setDownloadItems(Array.isArray(list) ? list : []);
    } catch {
      setDownloadItems([]);
    }
  }, []);

  const clearDownloads = useCallback(async () => {
    const invoke = getBrowserInvoke();
    if (!invoke) return;
    try {
      await invoke('browser_downloads_clear');
      setDownloadItems([]);
      setDownloadsUnread(false);
      onNotify('已清空下载列表');
    } catch (e) {
      onNotify(`清空失败：${e instanceof Error ? e.message : String(e)}`);
    }
  }, [onNotify]);

  const openDownloadItem = useCallback(async (id: string, reveal: boolean) => {
    const invoke = getBrowserInvoke();
    if (!invoke) return;
    try {
      await invoke('browser_open_download', { id, reveal });
    } catch (e) {
      onNotify(`${reveal ? '定位' : '打开'}失败：${e instanceof Error ? e.message : String(e)}`);
    }
  }, [onNotify]);

  const openDownloadsFolder = useCallback(async () => {
    const invoke = getBrowserInvoke();
    if (!invoke) return;
    try {
      await invoke('browser_open_downloads_dir');
    } catch (e) {
      onNotify(`打开下载目录失败：${e instanceof Error ? e.message : String(e)}`);
    }
  }, [onNotify]);

  const navigateTo = useCallback(async (raw: string) => {
    const normalized = normalizeUrl(raw);
    if (!normalized) {
      onNotify('网址无效');
      return;
    }
    addressInputRef.current?.blur();
    setNavState((prev) => ({
      ...prev,
      isEditing: false,
      loading: true,
    }));
    setHistoryOpen(false);
    setDownloadsOpen(false);
    setProxyOpen(false);
    setConfirmOpen(false);

    const invoke = getBrowserInvoke();
    if (!invoke) {
      setNavState((prev) => ({ ...prev, loading: false }));
      onNotify('当前为浏览器预览模式，请用系统浏览器打开');
      return;
    }

    try {
      const bounds = measureBounds();
      const proxy = proxyPrefs.enabled && proxyPrefs.url.trim() ? proxyPrefs.url.trim() : null;
      const state = await invoke<BrowserStateDto>('browser_open_url', {
        url: normalized,
        bounds,
        proxy,
      });
      setNavState((prev) => reconcileBrowserState(prev, state));
      // H9: If user opened an overlay or switched tab while IPC was in flight, hide immediately.
      if (occludedRef.current) {
        void setNativeVisible(false);
      }
    } catch (e) {
      setNavState((prev) => ({ ...exitAddressBarEdit(prev), loading: false }));
      onNotify(`加载失败：${e instanceof Error ? e.message : String(e)}`);
    }
  }, [measureBounds, onNotify, proxyPrefs.enabled, proxyPrefs.url, setNativeVisible]);

  const handleNavAction = useCallback(async (action: 'back' | 'forward' | 'reload') => {
    const invoke = getBrowserInvoke();
    if (!invoke || !browserActive) return;
    // Exit edit mode before native back/forward/reload so authoritative WebView2 URL always reflects in address bar.
    addressInputRef.current?.blur();
    setNavState((prev) => exitAddressBarEdit(prev));
    try {
      await invoke('browser_navigate', { action });
    } catch (e) {
      onNotify(`操作失败：${e instanceof Error ? e.message : String(e)}`);
    }
  }, [browserActive, onNotify]);

  const applyProxy = useCallback(async (next: ProxyPrefs) => {
    const cleanUrl = next.url.trim() || DEFAULT_PROXY_URL;
    if (next.enabled && !isValidProxyUrl(cleanUrl)) {
      onNotify('代理地址无效，仅支持 http:// 或 socks5://');
      return;
    }
    const saved: ProxyPrefs = { enabled: next.enabled, url: cleanUrl };

    const invoke = getBrowserInvoke();
    if (!invoke || !browserActive) {
      setProxyPrefs(saved);
      setProxyDraftUrl(cleanUrl);
      saveProxyPrefs(saved);
      onNotify(saved.enabled ? '已保存代理配置' : '已关闭独立代理');
      return;
    }

    // H10: Persist proxy prefs to state & localStorage ONLY after IPC succeeds.
    setProxyBusy(true);
    try {
      const bounds = measureBounds();
      const proxy = saved.enabled ? saved.url : null;
      const state = await invoke<BrowserStateDto>('browser_apply_proxy', { proxy, bounds });
      setProxyPrefs(saved);
      setProxyDraftUrl(cleanUrl);
      saveProxyPrefs(saved);
      setNavState((prev) => reconcileBrowserState(prev, state));
      if (occludedRef.current) {
        void setNativeVisible(false);
      }
      onNotify(saved.enabled ? '已应用代理' : '已切换直连');
    } catch (e) {
      onNotify(`代理切换失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setProxyBusy(false);
    }
  }, [browserActive, measureBounds, onNotify, setNativeVisible]);

  const handleOpenExternal = useCallback(async () => {
    const target = resolveExternalOpenUrl(navState);
    if (!target) {
      onNotify('当前页面没有可外部打开的 HTTP(S) 网址');
      return;
    }
    const ok = await openExternalUrl(target);
    if (!ok) {
      window.open(target, '_blank', 'noopener,noreferrer');
    }
  }, [navState, onNotify]);

  const handleSubmit = (e: FormEvent) => {
    e.preventDefault();
    void navigateTo(inputUrl);
  };

  // Close popovers on outside click / Escape
  useEffect(() => {
    if (!historyOpen && !downloadsOpen && !proxyOpen && !confirmOpen) return;
    const onDown = (e: MouseEvent) => {
      const target = e.target as Node;
      if (toolbarRef.current && !toolbarRef.current.contains(target) && !popupPanelRef.current?.contains(target)) {
        setHistoryOpen(false);
        setDownloadsOpen(false);
        setProxyOpen(false);
        setConfirmOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        setHistoryOpen(false);
        setDownloadsOpen(false);
        setProxyOpen(false);
        setConfirmOpen(false);
      }
    };
    window.addEventListener('mousedown', onDown);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('mousedown', onDown);
      window.removeEventListener('keydown', onKey);
    };
  }, [downloadsOpen, historyOpen, proxyOpen, confirmOpen]);

  // Replay spring enter animation when returning to the browser tab, and close page-local popovers when leaving
  useEffect(() => {
    if (active) {
      setEnterTick((t) => t + 1);
    } else {
      setHistoryOpen(false);
      setDownloadsOpen(false);
      setProxyOpen(false);
      setConfirmOpen(false);
    }
  }, [active]);

  // Anti-occlusion: hide immediately on tab switch / overlay / popover / empty state, restore + resync when clear
  useEffect(() => {
    if (!desktopAvailable) return;
    if (!browserActive || occluded) {
      void setNativeVisible(false);
      return;
    }
    let cancelled = false;
    const id = window.requestAnimationFrame(() => {
      void syncBounds(true).then(() => {
        // H9: Guard async completion against unmount or newly opened overlay.
        if (!cancelled && !occludedRef.current && browserActiveRef.current) {
          void setNativeVisible(true);
        }
      });
    });
    return () => {
      cancelled = true;
      window.cancelAnimationFrame(id);
    };
  }, [active, browserActive, desktopAvailable, occluded, setNativeVisible, syncBounds]);

  // #6082: Subscribe to authoritative WebView2 navigation/redirect/history state events
  useEffect(() => {
    if (!desktopAvailable) return;
    let activeSub = true;
    let unlistenNav: (() => void) | null = null;
    let unlistenDownload: (() => void) | null = null;

    const invoke = getBrowserInvoke();
    if (invoke) {
      void invoke<BrowserStateDto>('browser_get_state')
        .then((dto) => {
          if (activeSub && dto) {
            setNavState((prev) => reconcileBrowserState(prev, dto));
          }
        })
        .catch(() => {});
      void invoke<BrowserDownloadEntry[]>('browser_downloads_list')
        .then((list) => {
          if (activeSub && Array.isArray(list)) {
            setDownloadItems(list);
          }
        })
        .catch(() => {});
    }

    const tauriEvent = (window as unknown as {
      __TAURI__?: {
        event?: {
          listen?: <T>(ev: string, cb: (event: { payload: T }) => void) => Promise<() => void>;
        };
      };
    }).__TAURI__?.event;

    if (tauriEvent?.listen) {
      void tauriEvent
        .listen<BrowserStateDto>('uc-browser-state', (ev) => {
          if (!activeSub || !ev?.payload) return;
          setNavState((prev) => reconcileBrowserState(prev, ev.payload));
        })
        .then((fn) => {
          if (activeSub) unlistenNav = fn;
          else fn();
        })
        .catch(() => {});

      void tauriEvent
        .listen<BrowserDownloadEntry>('uc-browser-download', (ev) => {
          if (!activeSub || !ev?.payload) return;
          const item = ev.payload;
          setDownloadItems((prev) => {
            const idx = prev.findIndex((d) => d.id === item.id);
            if (idx >= 0) {
              const next = prev.slice();
              next[idx] = item;
              return next;
            }
            return [item, ...prev].slice(0, 50);
          });
          if (item.status === 'finished') {
            setDownloadsUnread(true);
            onNotify(`已下载：${item.fileName}`);
          } else if (item.status === 'failed') {
            onNotify(`下载失败：${item.fileName}`);
          }
        })
        .then((fn) => {
          if (activeSub) unlistenDownload = fn;
          else fn();
        })
        .catch(() => {});
    }

    return () => {
      activeSub = false;
      unlistenNav?.();
      unlistenDownload?.();
    };
  }, [desktopAvailable, onNotify]);

  // H8: Restore native child WebView when main window is restored from system tray or regains visibility
  useEffect(() => {
    if (!desktopAvailable) return;
    const tryRestore = () => {
      if (document.hidden || occludedRef.current || !browserActiveRef.current) return;
      void syncBounds(true).then(() => {
        if (!document.hidden && !occludedRef.current && browserActiveRef.current) {
          void setNativeVisible(true);
        }
      });
      const invoke = getBrowserInvoke();
      if (invoke) {
        void invoke<BrowserStateDto>('browser_get_state')
          .then((dto) => {
            if (dto) setNavState((prev) => reconcileBrowserState(prev, dto));
          })
          .catch(() => {});
      }
    };
    document.addEventListener('visibilitychange', tryRestore);
    window.addEventListener('focus', tryRestore);
    let unlisten: (() => void) | null = null;
    const tauriEvent = (window as unknown as {
      __TAURI__?: { event?: { listen?: (ev: string, cb: () => void) => Promise<() => void> } };
    }).__TAURI__?.event;
    if (tauriEvent?.listen) {
      void tauriEvent.listen('uc-window-restored', tryRestore).then((fn) => {
        unlisten = fn;
      }).catch(() => {});
    }
    return () => {
      document.removeEventListener('visibilitychange', tryRestore);
      window.removeEventListener('focus', tryRestore);
      unlisten?.();
    };
  }, [desktopAvailable, setNativeVisible, syncBounds]);

  // Always hide native child WebView when leaving the page
  useEffect(() => {
    return () => {
      if (rafRef.current !== null) {
        window.cancelAnimationFrame(rafRef.current);
        rafRef.current = null;
      }
      void setNativeVisible(false);
    };
  }, [setNativeVisible]);

  // Apply/remove cutouts in the same layout cycle as popup mount/unmount.
  useLayoutEffect(() => {
    if (nativePopupCutout && browserActive && !occluded) void syncBounds(true);
  }, [nativePopupCutout, browserActive, occluded, nativePanel, syncBounds]);

  // Sync bounds & floating-overlay cutouts across resizes, sidebar transitions,
  // DOM popover/toast/menu mount/unmount, and spring animation frames.
  useEffect(() => {
    if (!desktopAvailable || !browserActive || occluded) return;
    const el = viewportRef.current;
    if (!el) return;

    let until = 0;
    const step = () => {
      rafRef.current = null;
      void syncBounds();
      if (performance.now() < until) {
        rafRef.current = window.requestAnimationFrame(step);
      }
    };
    const scheduleSync = () => {
      until = performance.now() + 420;
      if (rafRef.current !== null) return;
      rafRef.current = window.requestAnimationFrame(step);
    };

    const ro = typeof ResizeObserver !== 'undefined' ? new ResizeObserver(scheduleSync) : null;
    ro?.observe(el);
    if (nativePopupCutout && popupPanelRef.current) ro?.observe(popupPanelRef.current);
    const mo = nativePopupCutout && typeof MutationObserver !== 'undefined'
      ? new MutationObserver(scheduleSync)
      : null;
    mo?.observe(document.body, { childList: true, subtree: true });
    window.addEventListener('resize', scheduleSync);
    document.addEventListener('contextmenu', scheduleSync);
    window.addEventListener('pointerdown', scheduleSync);
    window.addEventListener('keydown', scheduleSync);
    scheduleSync();

    return () => {
      ro?.disconnect();
      mo?.disconnect();
      window.removeEventListener('resize', scheduleSync);
      document.removeEventListener('contextmenu', scheduleSync);
      window.removeEventListener('pointerdown', scheduleSync);
      window.removeEventListener('keydown', scheduleSync);
      if (rafRef.current !== null) {
        window.cancelAnimationFrame(rafRef.current);
        rafRef.current = null;
      }
    };
  }, [browserActive, desktopAvailable, occluded, nativePopupCutout, nativePanel, navCollapsed, syncBounds]);

  return (
    <section
      aria-label="浏览器"
      aria-hidden={!active || undefined}
      style={{
        position: 'fixed',
        top: 48,
        right: 16,
        bottom: 16,
        left: navCollapsed ? 92 : 240,
        zIndex: 'var(--z-page)',
        display: active ? 'flex' : 'none',
        flexDirection: 'column',
        gap: 10,
        transition: 'left 0.26s var(--spring)',
      }}
    >
      {/* Top minimal toolbar */}
      <div
        key={`browser-bar-${enterTick}`}
        ref={toolbarRef}
        className="glass-island enter-top"
        style={{
          position: 'relative',
          zIndex: 'var(--z-page-sticky)',
          display: 'flex',
          alignItems: 'center',
          gap: 6,
          padding: '8px 10px',
          borderRadius: 'var(--radius-card)',
        }}
      >
        <button
          type="button"
          className="icon-btn"
          title="后退"
          aria-label="后退"
          disabled={!browserActive || !desktopAvailable || !canGoBack}
          onClick={() => void handleNavAction('back')}
        >
          <ArrowLeft size={15} />
        </button>
        <button
          type="button"
          className="icon-btn"
          title="前进"
          aria-label="前进"
          disabled={!browserActive || !desktopAvailable || !canGoForward}
          onClick={() => void handleNavAction('forward')}
        >
          <ArrowRight size={15} />
        </button>
        <button
          type="button"
          className="icon-btn"
          title="刷新"
          aria-label="刷新"
          disabled={!browserActive || !desktopAvailable}
          onClick={() => void handleNavAction('reload')}
        >
          <RotateCw size={14.5} className={loading ? 'uc-spin' : undefined} />
        </button>

        <form
          onSubmit={handleSubmit}
          style={{
            flex: 1,
            minWidth: 0,
            display: 'flex',
            alignItems: 'center',
            gap: 6,
          }}
        >
          <div
            style={{
              flex: 1,
              minWidth: 0,
              display: 'flex',
              alignItems: 'center',
              gap: 7,
              height: 32,
              padding: '0 10px',
              borderRadius: 'var(--radius-control)',
              background: 'var(--surface-input)',
              border: '1px solid var(--border-glass)',
            }}
          >
            <Globe size={13.5} style={{ color: 'var(--text-muted)', flexShrink: 0 }} />
            <input
              ref={addressInputRef}
              type="text"
              className="mono"
              value={inputUrl}
              onFocus={() => setNavState((prev) => ({ ...prev, isEditing: true }))}
              onBlur={() => setNavState((prev) => exitAddressBarEdit(prev))}
              onKeyDown={(e) => {
                if (e.key === 'Escape') {
                  e.preventDefault();
                  setNavState((prev) => exitAddressBarEdit(prev));
                  addressInputRef.current?.blur();
                }
              }}
              onChange={(e) => setNavState((prev) => ({ ...prev, isEditing: true, inputUrl: e.target.value }))}
              placeholder={addressPlaceholder}
              aria-label="网址"
              style={{
                flex: 1,
                minWidth: 0,
                background: 'transparent',
                border: 'none',
                boxShadow: 'none',
                fontSize: 12.5,
                color: 'var(--text-primary)',
                padding: 0,
              }}
            />
          </div>
        </form>

        <button
          type="button"
          className="ghost-btn"
          style={{
            height: 32,
            padding: '0 10px',
            borderRadius: 'var(--radius-control)',
            display: 'inline-flex',
            alignItems: 'center',
            gap: 5,
            fontSize: 12,
            whiteSpace: 'nowrap',
          }}
          onClick={() => void navigateTo(GEMINI_URL)}
          title={GEMINI_URL}
        >
          <Sparkles size={13} />
          Gemini
        </button>

        <button
          type="button"
          className="ghost-btn"
          style={{ height: 32, padding: '0 9px', borderRadius: 'var(--radius-control)', fontSize: 12, whiteSpace: 'nowrap', flexShrink: 0 }}
          title={wakeMode === 'bridge' ? '桥接唤醒；Gemini Agent 未打开时办公室回退邮件' : '邮件唤醒；点击切换桥接'}
          aria-label={wakeMode === 'bridge' ? '桥接唤醒，切换为邮件' : '邮件唤醒，切换为桥接'}
          disabled={!desktopAvailable || wakeModeBusy}
          onClick={() => void switchWakeMode()}
        >{wakeMode === 'bridge' ? '桥接唤醒' : '邮件唤醒'}</button>


        {/* Local, read-only confirmation policy; no web-page setting is modified. */}
        <div style={{ position: 'relative', flexShrink: 0 }}>
          <button
            type="button"
            className="ghost-btn"
            title="自动允许一次配置"
            aria-label="自动允许一次配置"
            aria-expanded={confirmOpen}
            disabled={!desktopAvailable || confirmBusy}
            style={{ height: 32, padding: '0 9px', borderRadius: 'var(--radius-control)', fontSize: 12, whiteSpace: 'nowrap' }}
            onClick={() => {
              const next = !confirmOpen;
              setHistoryOpen(false);
              setDownloadsOpen(false);
              setProxyOpen(false);
              setConfirmOpen(next);
              if (next) void loadConfirmPolicy();
            }}
          >自动允许{!confirmReady ? ' · 未知' : confirmPolicy.enabled ? ' · 开' : ' · 关'}</button>
          {(nativePopupCutout ? nativePanel === 'confirm' : confirmPresence.present) && (
            <div
              ref={popupPanelRef}
              className={popupClass}
              data-closing={(!nativePopupCutout && confirmPresence.closing) || undefined}
              role="dialog"
              aria-label="自动允许一次"
              style={{ backgroundColor: popupBackground, position: 'absolute', top: 'calc(100% + 8px)', right: 0, width: 320, maxHeight: 420, overflowY: 'auto', padding: 12, borderRadius: 'var(--radius-card)', zIndex: 'var(--z-popover)', display: 'flex', flexDirection: 'column', gap: 10 }}
            >
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                <span style={{ fontSize: 12.5, color: 'var(--text-primary)' }}>自动允许一次</span>
                <button type="button" role="switch" aria-label="自动允许一次" aria-checked={confirmDraft.enabled}
                  data-checked={confirmDraft.enabled ? 'true' : 'false'} className="toggle-switch"
                  disabled={!confirmReady || confirmBusy || (!confirmDraft.enabled && !confirmDraft.allowlist.length)}
                  onClick={() => setConfirmDraft(p => ({ ...p, enabled: !p.enabled }))}
                />
              </div>
              <span style={{ fontSize: 12, color: 'var(--text-primary)' }}>只读动作白名单</span>
              {confirmDraft.allowlist.map((p, i) => (
                <div key={p.connector + '\u0000' + p.summary} style={{ display: 'flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
                  <span style={{ flex: 1, minWidth: 0, fontSize: 12, overflowWrap: 'anywhere' }}>{p.connector} · {p.summary}</span>
                  <button type="button" className="icon-btn" aria-label={'移除 ' + p.connector + ' · ' + p.summary} disabled={confirmBusy}
                    onClick={() => setConfirmDraft(d => ({ enabled: d.enabled && d.allowlist.length > 1, allowlist: d.allowlist.filter((_, idx) => idx !== i) }))}><Trash2 size={13} /></button>
                </div>
              ))}
              <input type="text" aria-label="精确连接器名称" placeholder="连接器名称（精确匹配）" value={confirmConnector}
                maxLength={120} disabled={confirmBusy}
                onChange={e => setConfirmConnector(e.target.value)}
                style={{ width: '100%', height: 32, padding: '0 10px', borderRadius: 'var(--radius-control)', background: 'var(--surface-input)', border: '1px solid var(--border-glass)', fontSize: 12, color: 'var(--text-primary)' }} />
              <div role="group" aria-label="允许的只读动作" style={{ display: 'flex', flexWrap: 'wrap', gap: 4 }}>
                {confirmActions.map(action => (
                  <button key={action} type="button" className={`ghost-btn${confirmAction === action ? ' active' : ''}`}
                    aria-pressed={confirmAction === action} disabled={confirmBusy} onClick={() => setConfirmAction(action)}
                    style={{ fontSize: 11, padding: '4px 7px', borderRadius: 'var(--radius-control)', border: confirmAction === action ? '1px solid var(--accent-green)' : '1px solid var(--border-glass)' }}>{action}</button>
                ))}
              </div>
              <button type="button" className="ghost-btn" disabled={confirmBusy || !confirmConnector.trim() || !confirmAction || confirmDraft.allowlist.length >= 32 ||
                confirmDraft.allowlist.some(p => p.connector === confirmConnector.trim() && p.summary === confirmAction)}
                onClick={addConfirmPair}>添加</button>
              <button type="button" className="ghost-btn" disabled={!confirmReady || confirmBusy || (confirmDraft.enabled && !confirmDraft.allowlist.length)}
                onClick={() => void saveConfirmPolicy()}>{confirmBusy ? '应用中…' : '应用'}</button>
            </div>
          )}
        </div>

        {/* History button & dropdown */}
        <div style={{ position: 'relative' }}>
          <button
            type="button"
            className={`icon-btn${historyOpen ? ' active' : ''}`}
            title="历史记录"
            aria-label="历史记录"
            aria-expanded={historyOpen}
            onClick={() => {
              const next = !historyOpen;
              setDownloadsOpen(false);
              setProxyOpen(false);
              setConfirmOpen(false);
              setHistoryOpen(next);
              if (next) void loadHistory();
            }}
          >
            <History size={15} />
          </button>

          {(nativePopupCutout ? nativePanel === 'history' : historyPresence.present) && (
            <div
              ref={popupPanelRef}
              className={popupClass}
              data-closing={(!nativePopupCutout && historyPresence.closing) || undefined}
              role="dialog"
              aria-label="历史记录"
              style={{
                backgroundColor: popupBackground,
                position: 'absolute',
                top: 'calc(100% + 8px)',
                right: 0,
                width: 300,
                maxHeight: 340,
                padding: 8,
                borderRadius: 'var(--radius-card)',
                zIndex: 'var(--z-dropdown)',
                display: 'flex',
                flexDirection: 'column',
                gap: 6,
              }}
            >
              <div
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  padding: '2px 4px',
                }}
              >
                <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>历史记录</span>
                <button
                  type="button"
                  className="icon-btn"
                  title="清空"
                  aria-label="清空历史记录"
                  disabled={historyItems.length === 0 || !desktopAvailable}
                  onClick={() => void clearHistory()}
                >
                  <Trash2 size={13.5} />
                </button>
              </div>
              <div className="hairline" />
              <div style={{ overflowY: 'auto', display: 'flex', flexDirection: 'column', gap: 2 }}>
                {historyLoading ? (
                  <div style={{ padding: '14px 8px', textAlign: 'center', fontSize: 12, color: 'var(--text-muted)' }}>
                    读取中
                  </div>
                ) : historyItems.length === 0 ? (
                  <div style={{ padding: '14px 8px', textAlign: 'center', fontSize: 12, color: 'var(--text-muted)' }}>
                    暂无记录
                  </div>
                ) : (
                  historyItems.map((item, idx) => (
                    <button
                      key={`${item.url}-${item.visitedAt}-${idx}`}
                      type="button"
                      className="uc-menu-item"
                      style={{
                        display: 'flex',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: 8,
                        width: '100%',
                        padding: '7px 8px',
                        borderRadius: 'var(--radius-sm)',
                        textAlign: 'left',
                      }}
                      onClick={() => void navigateTo(item.url)}
                      title={item.url}
                    >
                      <span
                        style={{
                          flex: 1,
                          minWidth: 0,
                          overflow: 'hidden',
                          textOverflow: 'ellipsis',
                          whiteSpace: 'nowrap',
                          fontSize: 12.5,
                          color: 'var(--text-primary)',
                        }}
                      >
                        {item.title || readHost(item.url)}
                      </span>
                      <span
                        className="mono"
                        style={{ fontSize: 10.5, color: 'var(--text-muted)', flexShrink: 0 }}
                      >
                        {formatHistoryTime(item.visitedAt)}
                      </span>
                    </button>
                  ))
                )}
              </div>
            </div>
          )}
        </div>

        {/* Downloads button & dropdown */}
        <div style={{ position: 'relative' }}>
          <button
            type="button"
            className={`icon-btn${downloadsOpen ? ' active' : ''}`}
            title="下载记录"
            aria-label="下载记录"
            aria-expanded={downloadsOpen}
            aria-controls={(nativePopupCutout ? nativePanel === 'downloads' : downloadsPresence.present) ? 'browser-downloads-panel' : undefined}
            style={{ position: 'relative' }}
            onClick={() => {
              const next = !downloadsOpen;
              setHistoryOpen(false);
              setProxyOpen(false);
              setConfirmOpen(false);
              setDownloadsOpen(next);
              if (next) {
                setDownloadsUnread(false);
                void loadDownloads();
              }
            }}
          >
            <Download size={15} />
            {(downloadsUnread || downloadItems.some((d) => d.status === 'downloading')) && (
              <span
                className="status-dot online"
                aria-hidden="true"
                style={{ position: 'absolute', top: 5, right: 5, width: 5, height: 5 }}
              />
            )}
          </button>

          {(nativePopupCutout ? nativePanel === 'downloads' : downloadsPresence.present) && (
            <div
              ref={popupPanelRef}
              id="browser-downloads-panel"
              className={popupClass}
              data-closing={(!nativePopupCutout && downloadsPresence.closing) || undefined}
              role="dialog"
              aria-label="下载记录"
              style={{
                backgroundColor: popupBackground,
                position: 'absolute',
                top: 'calc(100% + 8px)',
                right: 0,
                width: 'min(320px, calc(100vw - 32px))',
                maxHeight: 340,
                boxSizing: 'border-box',
                overflow: 'hidden',
                zIndex: 'var(--z-dropdown)',
                padding: 8,
                borderRadius: 'var(--radius-card)',
                display: 'flex',
                flexDirection: 'column',
                gap: 6,
              }}
            >
              <div
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  padding: '2px 4px',
                }}
              >
                <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>下载记录</span>
                <div style={{ display: 'flex', alignItems: 'center', gap: 4 }}>
                  <button
                    type="button"
                    className="icon-btn"
                    title="打开下载文件夹"
                    aria-label="打开下载文件夹"
                    disabled={!desktopAvailable}
                    onClick={() => void openDownloadsFolder()}
                  >
                    <FolderOpen size={13.5} />
                  </button>
                  <button
                    type="button"
                    className="icon-btn"
                    title="清空列表"
                    aria-label="清空下载列表"
                    disabled={downloadItems.length === 0 || !desktopAvailable}
                    onClick={() => void clearDownloads()}
                  >
                    <Trash2 size={13.5} />
                  </button>
                </div>
              </div>
              <div className="hairline" />
              <div style={{ minHeight: 0, overflowY: 'auto', display: 'flex', flexDirection: 'column', gap: 4 }}>
                {downloadItems.length === 0 ? (
                  <div style={{ padding: '14px 8px', textAlign: 'center', fontSize: 12, color: 'var(--text-muted)' }}>
                    暂无下载
                  </div>
                ) : (
                  downloadItems.map((item) => (
                    <div
                      key={item.id}
                      style={{
                        display: 'flex',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: 8,
                        padding: '7px 8px',
                        borderRadius: 'var(--radius-sm)',
                        background: 'var(--surface-input)',
                      }}
                    >
                      <div style={{ flex: 1, minWidth: 0, display: 'flex', flexDirection: 'column', gap: 2 }}>
                        <span
                          style={{
                            overflow: 'hidden',
                            textOverflow: 'ellipsis',
                            whiteSpace: 'nowrap',
                            fontSize: 12.5,
                            color: 'var(--text-primary)',
                          }}
                          title={item.path}
                        >
                          {item.fileName}
                        </span>
                        <span className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>
                          {item.status === 'downloading'
                            ? '下载中…'
                            : item.status === 'failed'
                              ? '下载失败'
                              : formatHistoryTime(item.finishedAt ?? item.startedAt)}
                        </span>
                      </div>
                      {item.status === 'finished' && (
                        <div style={{ display: 'flex', alignItems: 'center', gap: 2, flexShrink: 0 }}>
                          <button
                            type="button"
                            className="icon-btn"
                            title="在文件夹中显示"
                            aria-label="在文件夹中显示"
                            onClick={() => void openDownloadItem(item.id, true)}
                          >
                            <FolderOpen size={13} />
                          </button>
                          <button
                            type="button"
                            className="icon-btn"
                            title="打开文件"
                            aria-label="打开文件"
                            onClick={() => void openDownloadItem(item.id, false)}
                          >
                            <ExternalLink size={13} />
                          </button>
                        </div>
                      )}
                    </div>
                  ))
                )}
              </div>
            </div>
          )}
        </div>

        {/* Proxy toggle/popover */}
        <div style={{ position: 'relative' }}>
          <button
            type="button"
            className={`icon-btn${proxyOpen ? ' active' : ''}`}
            title={proxyPrefs.enabled ? `代理已开启 (${proxyPrefs.url})` : '代理设置'}
            aria-label="代理设置"
            aria-expanded={proxyOpen}
            style={{ position: 'relative' }}
            onClick={() => {
              const next = !proxyOpen;
              setHistoryOpen(false);
              setDownloadsOpen(false);
              setConfirmOpen(false);
              setProxyDraftUrl(proxyPrefs.url);
              setProxyOpen(next);
            }}
          >
            <Shield size={15} />
            {proxyPrefs.enabled && (
              <span
                className="status-dot online"
                aria-hidden="true"
                style={{ position: 'absolute', top: 5, right: 5, width: 5, height: 5 }}
              />
            )}
          </button>

          {(nativePopupCutout ? nativePanel === 'proxy' : proxyPresence.present) && (
            <div
              ref={popupPanelRef}
              className={popupClass}
              data-closing={(!nativePopupCutout && proxyPresence.closing) || undefined}
              role="dialog"
              aria-label="独立代理"
              style={{
                backgroundColor: popupBackground,
                position: 'absolute',
                top: 'calc(100% + 8px)',
                right: 0,
                width: 268,
                padding: 12,
                borderRadius: 'var(--radius-card)',
                zIndex: 'var(--z-popover)',
                display: 'flex',
                flexDirection: 'column',
                gap: 10,
              }}
            >
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                <span style={{ fontSize: 12.5, color: 'var(--text-primary)' }}>独立代理</span>
                <button
                  type="button"
                  role="switch"
                  aria-checked={proxyPrefs.enabled}
                  disabled={proxyBusy}
                  onClick={() => void applyProxy({ enabled: !proxyPrefs.enabled, url: proxyDraftUrl })}
                  style={{
                    width: 34,
                    height: 18,
                    borderRadius: 'var(--radius-pill)',
                    background: proxyPrefs.enabled ? 'var(--accent-green)' : 'var(--surface-track)',
                    border: '1px solid var(--border-glass)',
                    position: 'relative',
                    padding: 0,
                  }}
                >
                  <span
                    aria-hidden="true"
                    style={{
                      position: 'absolute',
                      top: 2,
                      left: proxyPrefs.enabled ? 17 : 2,
                      width: 12,
                      height: 12,
                      borderRadius: 'var(--radius-pill)',
                      background: 'var(--accent-white)',
                      transition: 'left 0.16s var(--ease-smooth)',
                    }}
                  />
                </button>
              </div>
              <input
                type="text"
                className="mono"
                value={proxyDraftUrl}
                onChange={(e) => setProxyDraftUrl(e.target.value)}
                placeholder={DEFAULT_PROXY_URL}
                aria-label="代理地址"
                style={{
                  width: '100%',
                  height: 32,
                  padding: '0 10px',
                  borderRadius: 'var(--radius-control)',
                  background: 'var(--surface-input)',
                  border: '1px solid var(--border-glass)',
                  fontSize: 12,
                  color: 'var(--text-primary)',
                }}
              />
              <button
                type="button"
                className="ghost-btn"
                disabled={proxyBusy}
                style={{
                  width: '100%',
                  height: 30,
                  borderRadius: 'var(--radius-control)',
                  fontSize: 12,
                }}
                onClick={() => void applyProxy({ enabled: proxyPrefs.enabled, url: proxyDraftUrl })}
              >
                {proxyBusy ? '应用中…' : '应用'}
              </button>
            </div>
          )}
        </div>

        <button
          type="button"
          className="icon-btn"
          title={externalOpenUrl ? '在系统浏览器中打开' : '当前页面无有效 HTTP(S) 网址'}
          aria-label="在系统浏览器中打开"
          disabled={!externalOpenUrl}
          onClick={() => void handleOpenExternal()}
        >
          <ExternalLink size={14.5} />
        </button>
      </div>

      {/* Transparent viewport: reveals UC dot-matrix background when empty; rounded frame when active */}
      <div
        ref={viewportRef}
        style={{
          flex: 1,
          minHeight: 0,
          position: 'relative',
          borderRadius: 'var(--radius-card)',
          border: browserActive ? '1px solid var(--border-glass)' : '1px solid transparent',
          overflow: 'hidden',
          background: 'transparent',
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'center',
        }}
      >
        {!browserActive && (
          <div
            key={`browser-empty-${enterTick}`}
            className="enter-pop"
            style={{
              display: 'flex',
              flexDirection: 'column',
              alignItems: 'center',
              gap: 12,
              width: 'min(440px, 90%)',
            }}
          >
            <form
              onSubmit={handleSubmit}
              className="glass-island"
              style={{
                width: '100%',
                display: 'flex',
                alignItems: 'center',
                gap: 8,
                padding: '8px 10px',
                borderRadius: 'var(--radius-island)',
              }}
            >
              <Globe size={15} style={{ color: 'var(--text-muted)', flexShrink: 0, marginLeft: 4 }} />
              <input
                type="text"
                className="mono"
                value={inputUrl}
                onFocus={() => setNavState((prev) => ({ ...prev, isEditing: true }))}
                onBlur={() => setNavState((prev) => exitAddressBarEdit(prev))}
                onChange={(e) => setNavState((prev) => ({ ...prev, isEditing: true, inputUrl: e.target.value }))}
                placeholder="https://gemini.google.com"
                aria-label="输入网址"
                style={{
                  flex: 1,
                  minWidth: 0,
                  background: 'transparent',
                  border: 'none',
                  boxShadow: 'none',
                  fontSize: 13,
                  color: 'var(--text-primary)',
                  padding: '4px 0',
                }}
              />
              <button
                type="submit"
                className="primary-btn"
                style={{
                  height: 30,
                  padding: '0 12px',
                  borderRadius: 'var(--radius-control)',
                  fontSize: 12.5,
                  whiteSpace: 'nowrap',
                }}
              >
                打开
              </button>
            </form>

            <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
              <button
                type="button"
                className="ghost-btn"
                style={{
                  height: 30,
                  padding: '0 12px',
                  borderRadius: 'var(--radius-pill)',
                  display: 'inline-flex',
                  alignItems: 'center',
                  gap: 6,
                  fontSize: 12,
                }}
                onClick={() => void navigateTo(GEMINI_URL)}
              >
                <Sparkles size={13} />
                Gemini
              </button>
              {!desktopAvailable && (
                <span
                  className="mono"
                  style={{ fontSize: 11, color: 'var(--text-muted)' }}
                >
                  桌面端可用
                </span>
              )}
            </div>
          </div>
        )}
      </div>
    </section>
  );
}
