import type { BrowserStateDto, BrowserUrlKind } from '../api/types';

export interface BrowserNavSyncState {
  active: boolean;
  currentUrl: string | null;
  urlKind: BrowserUrlKind;
  inputUrl: string;
  canGoBack: boolean;
  canGoForward: boolean;
  loading: boolean;
  isEditing: boolean;
  lastInstanceId: number;
  lastSeq: number;
}

export const INITIAL_BROWSER_NAV_SYNC_STATE: BrowserNavSyncState = {
  active: false,
  currentUrl: null,
  urlKind: 'none',
  inputUrl: '',
  canGoBack: false,
  canGoForward: false,
  loading: false,
  isEditing: false,
  lastInstanceId: 0,
  lastSeq: 0,
};

function isDisplayableHttpUrl(url: string | null | undefined): boolean {
  if (typeof url !== 'string') return false;
  const trimmed = url.trim();
  if (!trimmed) return false;
  const low = trimmed.toLowerCase();
  return low.startsWith('http://') || low.startsWith('https://');
}

function isDisplayableAboutUrl(url: string | null | undefined): boolean {
  if (typeof url !== 'string') return false;
  const trimmed = url.trim();
  if (!trimmed || trimmed.length > 128) return false;
  if (/[\s\u0000-\u001f\u007f]/.test(trimmed)) return false;
  const low = trimmed.toLowerCase();
  return low.startsWith('about:') && trimmed.length > 'about:'.length;
}

function resolveIncomingSource(
  incoming: BrowserStateDto,
): { url: string | null; urlKind: BrowserUrlKind } {
  const raw = typeof incoming.url === 'string' ? incoming.url.trim() : '';
  const explicitKind = incoming.urlKind;
  if (explicitKind === 'http') {
    return isDisplayableHttpUrl(raw)
      ? { url: raw, urlKind: 'http' }
      : { url: null, urlKind: 'unknown' };
  }
  if (explicitKind === 'about') {
    return isDisplayableAboutUrl(raw)
      ? { url: raw.toLowerCase(), urlKind: 'about' }
      : { url: null, urlKind: 'non_http' };
  }
  if (explicitKind === 'non_http') {
    return { url: null, urlKind: 'non_http' };
  }
  if (explicitKind === 'unknown') {
    return { url: null, urlKind: 'unknown' };
  }
  if (explicitKind === 'none') {
    return { url: null, urlKind: 'none' };
  }
  // Fallback when urlKind is omitted: classify strictly from incoming.url and NEVER keep stale HTTP origin.
  if (isDisplayableHttpUrl(raw)) {
    return { url: raw, urlKind: 'http' };
  }
  if (isDisplayableAboutUrl(raw)) {
    return { url: raw.toLowerCase(), urlKind: 'about' };
  }
  if (raw.length > 0) {
    return { url: null, urlKind: 'non_http' };
  }
  return { url: null, urlKind: 'unknown' };
}

/**
 * Reconcile an authoritative `BrowserStateDto` from WebView2 (via `uc-browser-state` event
 * or IPC return) into outer toolbar UI state (#6082 / #6084):
 *
 * - Strictly enforces monotonic `(instanceId, seq)` ordering so delayed events from a
 *   destroyed WebView2 or slower earlier navigation can NEVER overwrite a newer state.
 * - Updates `currentUrl`, `urlKind`, `canGoBack`, `canGoForward`, and `loading` strictly
 *   from real WebView2 state. When the real document navigates to `about:blank`, another
 *   non-HTTP source, or native `Source()` fails (`unknown`), the previous HTTP origin is
 *   NEVER retained.
 * - Updates `inputUrl` automatically when the user is NOT actively editing the address bar;
 *   if the user is actively typing (`isEditing === true`), preserves their draft until blur/Escape.
 */
export function reconcileBrowserState(
  prev: BrowserNavSyncState,
  incoming: BrowserStateDto | null | undefined,
): BrowserNavSyncState {
  if (!incoming) return prev;

  const nextInst = typeof incoming.instanceId === 'number' ? incoming.instanceId : prev.lastInstanceId;
  const nextSeq = typeof incoming.seq === 'number' ? incoming.seq : prev.lastSeq;

  if (nextInst < prev.lastInstanceId) {
    return prev;
  }
  if (nextInst === prev.lastInstanceId && nextSeq < prev.lastSeq) {
    return prev;
  }
  if (
    nextInst === prev.lastInstanceId &&
    nextSeq === prev.lastSeq &&
    prev.lastSeq > 0
  ) {
    return prev;
  }

  if (incoming.active === false) {
    return {
      ...prev,
      active: false,
      currentUrl: null,
      urlKind: 'none',
      inputUrl: prev.isEditing ? prev.inputUrl : '',
      canGoBack: false,
      canGoForward: false,
      loading: false,
      lastInstanceId: nextInst,
      lastSeq: nextSeq,
    };
  }

  const { url: nextUrl, urlKind: nextUrlKind } = resolveIncomingSource(incoming);
  const nextCanBack =
    typeof incoming.canGoBack === 'boolean' ? incoming.canGoBack : prev.canGoBack;
  const nextCanFwd =
    typeof incoming.canGoForward === 'boolean' ? incoming.canGoForward : prev.canGoForward;
  const nextLoading =
    typeof incoming.isLoading === 'boolean' ? incoming.isLoading : prev.loading;

  return {
    ...prev,
    active: true,
    currentUrl: nextUrl,
    urlKind: nextUrlKind,
    inputUrl: prev.isEditing ? prev.inputUrl : (nextUrl ?? ''),
    canGoBack: nextCanBack,
    canGoForward: nextCanFwd,
    loading: nextLoading,
    lastInstanceId: nextInst,
    lastSeq: nextSeq,
  };
}

/**
 * When the address bar loses focus or user hits Escape without submitting, exit edit mode
 * and snap an active browser's address bar back to the latest authoritative committed URL
 * (or empty string when current page is non-HTTP / unknown) so stale drafts never masquerade
 * as the active page URL. When no page is active yet, preserve the typed draft on blur.
 */
export function exitAddressBarEdit(prev: BrowserNavSyncState): BrowserNavSyncState {
  return {
    ...prev,
    isEditing: false,
    inputUrl: prev.active ? (prev.currentUrl ?? '') : prev.inputUrl,
  };
}

/**
 * Resolve the URL eligible for "Open in system browser" (#6084):
 * strictly uses the authoritative committed HTTP(S) page URL and NEVER falls back to an
 * uncommitted address-bar edit draft, `about:blank`, non-HTTP/unknown states, or a stale URL.
 */
export function resolveExternalOpenUrl(state: BrowserNavSyncState): string | null {
  if (!state.active || state.urlKind !== 'http' || typeof state.currentUrl !== 'string') {
    return null;
  }
  return isDisplayableHttpUrl(state.currentUrl) ? state.currentUrl.trim() : null;
}
