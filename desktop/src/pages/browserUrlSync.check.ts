import {
  INITIAL_BROWSER_NAV_SYNC_STATE,
  exitAddressBarEdit,
  reconcileBrowserState,
  resolveExternalOpenUrl,
} from './browserUrlSync.ts';

let passed = 0;
function assertEq<T>(actual: T, expected: T, label: string) {
  if (actual !== expected) {
    throw new Error(`${label}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
  }
}
const assert = { equal: <T>(a: T, b: T) => assertEq(a, b, 'assert.equal') };

function check(name: string, fn: () => void) {
  fn();
  passed += 1;
  console.log(`  ok   ${name}`);
}

check('#6082 back/forward updates outer address bar and canGoBack/canGoForward from real WebView2 events', () => {
  let st = INITIAL_BROWSER_NAV_SYNC_STATE;
  st = reconcileBrowserState(st, {
    active: true,
    visible: true,
    url: 'https://example.com/',
    urlKind: 'http',
    title: 'Example Domain',
    proxy: null,
    canGoBack: false,
    canGoForward: false,
    isLoading: false,
    instanceId: 1,
    seq: 2,
  });
  assert.equal(st.active, true);
  assert.equal(st.currentUrl, 'https://example.com/');
  assert.equal(st.urlKind, 'http');
  assert.equal(st.inputUrl, 'https://example.com/');
  assert.equal(st.canGoBack, false);
  assert.equal(st.canGoForward, false);
  assert.equal(resolveExternalOpenUrl(st), 'https://example.com/');

  // Navigate via link click / redirect to IANA
  st = reconcileBrowserState(st, {
    active: true,
    visible: true,
    url: 'https://www.iana.org/domains/reserved',
    urlKind: 'http',
    title: 'IANA',
    proxy: null,
    canGoBack: true,
    canGoForward: false,
    isLoading: false,
    instanceId: 1,
    seq: 4,
  });
  assert.equal(st.currentUrl, 'https://www.iana.org/domains/reserved');
  assert.equal(st.inputUrl, 'https://www.iana.org/domains/reserved');
  assert.equal(st.canGoBack, true);
  assert.equal(st.canGoForward, false);

  // Click Back -> real WebView2 SourceChanged/HistoryChanged fires with example.com
  st = reconcileBrowserState(st, {
    active: true,
    visible: true,
    url: 'https://example.com/',
    urlKind: 'http',
    title: 'Example Domain',
    proxy: null,
    canGoBack: false,
    canGoForward: true,
    isLoading: false,
    instanceId: 1,
    seq: 5,
  });
  assert.equal(st.currentUrl, 'https://example.com/');
  assert.equal(st.inputUrl, 'https://example.com/');
  assert.equal(st.canGoBack, false);
  assert.equal(st.canGoForward, true);

  // Click Forward -> returns to IANA
  st = reconcileBrowserState(st, {
    active: true,
    visible: true,
    url: 'https://www.iana.org/domains/reserved',
    urlKind: 'http',
    title: 'IANA',
    proxy: null,
    canGoBack: true,
    canGoForward: false,
    isLoading: false,
    instanceId: 1,
    seq: 6,
  });
  assert.equal(st.inputUrl, 'https://www.iana.org/domains/reserved');
  assert.equal(st.canGoBack, true);
  assert.equal(st.canGoForward, false);
});

check('same-document SPA history pushState and HTTP redirect update address bar', () => {
  let st = reconcileBrowserState(INITIAL_BROWSER_NAV_SYNC_STATE, {
    active: true,
    visible: true,
    url: 'https://gemini.google.com/app',
    urlKind: 'http',
    title: 'Gemini',
    proxy: null,
    canGoBack: false,
    canGoForward: false,
    isLoading: false,
    instanceId: 1,
    seq: 1,
  });
  st = reconcileBrowserState(st, {
    active: true,
    visible: true,
    url: 'https://gemini.google.com/app/conv-123',
    urlKind: 'http',
    title: 'Gemini',
    proxy: null,
    canGoBack: true,
    canGoForward: false,
    isLoading: false,
    instanceId: 1,
    seq: 2,
  });
  assert.equal(st.currentUrl, 'https://gemini.google.com/app/conv-123');
  assert.equal(st.inputUrl, 'https://gemini.google.com/app/conv-123');
  assert.equal(st.canGoBack, true);
});

check('stale older seq and stale previous webview instanceId cannot overwrite newer navigation', () => {
  let st = reconcileBrowserState(INITIAL_BROWSER_NAV_SYNC_STATE, {
    active: true,
    visible: true,
    url: 'https://new.example/final',
    urlKind: 'http',
    title: 'Final',
    proxy: null,
    canGoBack: true,
    canGoForward: false,
    isLoading: false,
    instanceId: 2,
    seq: 10,
  });

  // Delayed lower seq on same instance
  st = reconcileBrowserState(st, {
    active: true,
    visible: true,
    url: 'https://old.example/stale-seq',
    urlKind: 'http',
    title: 'Stale',
    proxy: null,
    canGoBack: false,
    canGoForward: true,
    isLoading: true,
    instanceId: 2,
    seq: 9,
  });
  assert.equal(st.currentUrl, 'https://new.example/final');
  assert.equal(st.inputUrl, 'https://new.example/final');

  // Delayed higher seq from destroyed previous instanceId 1
  st = reconcileBrowserState(st, {
    active: true,
    visible: true,
    url: 'https://old.example/destroyed-window',
    urlKind: 'http',
    title: 'OldWin',
    proxy: null,
    canGoBack: false,
    canGoForward: false,
    isLoading: false,
    instanceId: 1,
    seq: 999,
  });
  assert.equal(st.currentUrl, 'https://new.example/final');
  assert.equal(st.inputUrl, 'https://new.example/final');
  assert.equal(st.lastInstanceId, 2);
});

check('editing draft is separated from committed URL, preserved while typing, and external open never uses draft', () => {
  let st = reconcileBrowserState(INITIAL_BROWSER_NAV_SYNC_STATE, {
    active: true,
    visible: true,
    url: 'https://example.com/',
    urlKind: 'http',
    title: 'Example',
    proxy: null,
    canGoBack: false,
    canGoForward: false,
    isLoading: false,
    instanceId: 1,
    seq: 1,
  });

  // User focuses address bar and starts typing an uncommitted draft URL
  st = { ...st, isEditing: true, inputUrl: 'https://draft.typing' };
  // External open MUST still target committed URL, NOT uncommitted draft
  assert.equal(resolveExternalOpenUrl(st), 'https://example.com/');

  // Meanwhile a redirect / SPA navigation commits in WebView2
  st = reconcileBrowserState(st, {
    active: true,
    visible: true,
    url: 'https://www.iana.org/domains/reserved',
    urlKind: 'http',
    title: 'IANA',
    proxy: null,
    canGoBack: true,
    canGoForward: false,
    isLoading: false,
    instanceId: 1,
    seq: 2,
  });
  // Authoritative currentUrl & history buttons update immediately, draft text is NOT clobbered
  assert.equal(st.currentUrl, 'https://www.iana.org/domains/reserved');
  assert.equal(st.canGoBack, true);
  assert.equal(st.inputUrl, 'https://draft.typing');
  assert.equal(resolveExternalOpenUrl(st), 'https://www.iana.org/domains/reserved');

  // User blurs / presses Escape without submitting -> address bar snaps to true committed URL
  st = exitAddressBarEdit(st);
  assert.equal(st.isEditing, false);
  assert.equal(st.inputUrl, 'https://www.iana.org/domains/reserved');
});

check('#6084 real about:blank replaces stale HTTP origin and disables external open', () => {
  let st = reconcileBrowserState(INITIAL_BROWSER_NAV_SYNC_STATE, {
    active: true,
    visible: true,
    url: 'https://example.com/',
    urlKind: 'http',
    title: 'Example',
    proxy: null,
    canGoBack: false,
    canGoForward: false,
    isLoading: false,
    instanceId: 1,
    seq: 1,
  });
  assert.equal(resolveExternalOpenUrl(st), 'https://example.com/');

  // Real navigation to about:blank MUST show real about:blank, NEVER retain example.com
  st = reconcileBrowserState(st, {
    active: true,
    visible: true,
    url: 'about:blank',
    urlKind: 'about',
    title: null,
    proxy: null,
    canGoBack: true,
    canGoForward: false,
    isLoading: false,
    instanceId: 1,
    seq: 2,
  });
  assert.equal(st.active, true);
  assert.equal(st.urlKind, 'about');
  assert.equal(st.currentUrl, 'about:blank');
  assert.equal(st.inputUrl, 'about:blank');
  assert.equal(st.canGoBack, true);
  assert.equal(resolveExternalOpenUrl(st), null);

  // Back from about:blank restores real HTTP origin and external open
  st = reconcileBrowserState(st, {
    active: true,
    visible: true,
    url: 'https://example.com/',
    urlKind: 'http',
    title: 'Example',
    proxy: null,
    canGoBack: false,
    canGoForward: true,
    isLoading: false,
    instanceId: 1,
    seq: 3,
  });
  assert.equal(st.urlKind, 'http');
  assert.equal(st.currentUrl, 'https://example.com/');
  assert.equal(st.inputUrl, 'https://example.com/');
  assert.equal(resolveExternalOpenUrl(st), 'https://example.com/');
});

check('#6084 non-HTTP or unknown native source clears stale HTTP origin and blocks stale external open', () => {
  let st = reconcileBrowserState(INITIAL_BROWSER_NAV_SYNC_STATE, {
    active: true,
    visible: true,
    url: 'https://example.com/',
    urlKind: 'http',
    title: 'Example',
    proxy: null,
    canGoBack: false,
    canGoForward: false,
    isLoading: false,
    instanceId: 1,
    seq: 1,
  });

  // Native core.Source() read failure -> urlKind='unknown', currentUrl=null, inputUrl=''
  st = reconcileBrowserState(st, {
    active: true,
    visible: true,
    url: null,
    urlKind: 'unknown',
    title: null,
    proxy: null,
    canGoBack: true,
    canGoForward: false,
    isLoading: false,
    instanceId: 1,
    seq: 2,
  });
  assert.equal(st.active, true);
  assert.equal(st.urlKind, 'unknown');
  assert.equal(st.currentUrl, null);
  assert.equal(st.inputUrl, '');
  assert.equal(resolveExternalOpenUrl(st), null);

  // If user typed a draft while unknown, external open still returns null and blur clears draft
  st = { ...st, isEditing: true, inputUrl: 'https://draft.example' };
  assert.equal(resolveExternalOpenUrl(st), null);
  st = exitAddressBarEdit(st);
  assert.equal(st.isEditing, false);
  assert.equal(st.inputUrl, '');

  // Other non-HTTP document (e.g. edge:// or data:) also clears URL and distinguishes non_http
  st = reconcileBrowserState(st, {
    active: true,
    visible: true,
    url: null,
    urlKind: 'non_http',
    title: null,
    proxy: null,
    canGoBack: true,
    canGoForward: false,
    isLoading: false,
    instanceId: 1,
    seq: 3,
  });
  assert.equal(st.urlKind, 'non_http');
  assert.equal(st.currentUrl, null);
  assert.equal(st.inputUrl, '');
  assert.equal(resolveExternalOpenUrl(st), null);
});

console.log(`\n${passed} passed, 0 failed`);
