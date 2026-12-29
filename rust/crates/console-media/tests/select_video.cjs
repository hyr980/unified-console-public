// Offline behavioral test for the Bilibili `SELECT_VIDEO` fragment in src/online.rs.
// No network, no real browser: a minimal fake DOM drives the real generated script
// with synthetic __INITIAL_STATE__ / canonical / player data-cid combinations.
// Run: node rust/crates/console-media/tests/select_video.cjs
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');

const rust = fs.readFileSync(path.join(__dirname, '../src/online.rs'), 'utf8');
function fragment(name) {
  const open = new RegExp('const ' + name + ': &str = r#+"([\\s\\S]*?)"#+;');
  const m = rust.match(open);
  if (!m) throw new Error('fragment not found: ' + name);
  return m[1];
}
const SELECT_VIDEO = fragment('SELECT_VIDEO');

// Build a synthetic Bilibili episode page and execute the real SELECT_VIDEO fragment.
// settings: { reqPage, urlP, canonical (string|null), stateCid, pages, playerCid, itemCid }
function runSelect(s) {
  const href = `https://www.bilibili.com/video/BV17x411w7KC${s.urlP == null ? '' : '?p=' + s.urlP}`;
  const pageItems = (s.pages || []).map((p) => ({
    getAttribute: (k) => {
      if (k === 'data-page') return String(p.page);
      if (k === 'data-cid') {
        // `itemCid` (when given) overrides the episode-list cid for the requested page,
        // to simulate a list item disagreeing with the hydrated target cid.
        if (s.itemCid != null && p.page === s.reqPage) return String(s.itemCid);
        return String(p.cid);
      }
      return null;
    },
  }));
  const playerBox = {
    getAttribute: (k) => (s.playerCid != null && k === 'data-cid' ? String(s.playerCid) : null),
  };
  const video = {
    currentTime: 12,
    seeking: false,
    error: null,
    getBoundingClientRect: () => ({ top: 0, left: 0, right: 320, bottom: 180 }),
    closest: (sel) => {
      if (sel === '[data-cid]') return s.playerCid != null ? playerBox : null;
      return { getAttribute: (k) => (k === 'data-bvid' ? 'BV17x411w7KC' : null) };
    },
  };
  const document = {
    querySelectorAll: (sel) => {
      if (sel.includes('video')) return [video];
      if (sel === '[data-page][data-cid]') return pageItems;
      return [];
    },
    querySelector: (sel) => {
      if (sel === 'link[rel="canonical"]') return s.canonical == null ? null : { href: s.canonical };
      return null;
    },
  };
  const window = {
    __INITIAL_STATE__: {
      cid: s.stateCid,
      videoData: { pages: s.pages || [] },
    },
  };
  window.top = window;
  const location = new URL(href);
  const p = {
    bvid: 'BV17x411w7KC',
    page: s.reqPage,
    cid: s.cid == null ? undefined : s.cid,
    ...(s.cid == null ? {} : { cid: s.cid }),
  };
  const fn = new Function(
    'p', 'window', 'document', 'location', 'innerWidth', 'innerHeight', 'getComputedStyle',
    `${SELECT_VIDEO}\nreturn {ok:true, selected: video.currentTime};`
      + `\n} catch (e) { return {ok:false, code:'threw', missing_reason:String(e && e.message || e)}; }`,
  );
  try {
    const out = fn(p, window, document, location, 1280, 720, () => ({ visibility: 'visible', opacity: 1 }));
    return { ok: out.ok, code: out.code, missing_reason: out.missing_reason, selected: out.selected,
      expectedCid: window.__ucExpectedCid, observedCid: window.__ucObservedCid };
  } catch (e) {
    // SELECT_VIDEO is a bare fragment (relies on enclosing try/catch in the full script).
    return { ok: false, code: 'threw', missing_reason: String(e && e.message || e) };
  }
}

const pages = [
  { page: 1, cid: 1001 },
  { page: 2, cid: 2002 },
  { page: 3, cid: 3003 },
];

// 1) Baseline: matching player cid / state cid / page passes.
{
  const r = runSelect({ reqPage: 2, urlP: 2, canonical: 'https://www.bilibili.com/video/BV17x411w7KC?p=2', stateCid: 2002, pages, playerCid: 2002, itemCid: 2002, cid: '2002' });
  assert.equal(r.ok, true, 'baseline should pass: ' + JSON.stringify(r));
}

// 2) M4 core: player data-cid EXPLICITLY conflicts with target cid, even though the
//    page's episode list contains the expected cid (old `every(id !== target)` bypassed).
{
  const r = runSelect({ reqPage: 2, urlP: 2, canonical: 'https://www.bilibili.com/video/BV17x411w7KC?p=2', stateCid: 0, pages: [], playerCid: 9999, itemCid: 2002, cid: '2002' });
  assert.equal(r.ok, false, 'explicit player cid conflict must be rejected');
  assert.equal(r.code, 'video-missing', 'conflict should drop the player candidate: ' + JSON.stringify(r));
}

// 3) Player has no explicit data-cid: fall back to episode-list item cid as auxiliary.
{
  const ok = runSelect({ reqPage: 2, urlP: 2, canonical: 'https://www.bilibili.com/video/BV17x411w7KC?p=2', stateCid: 2002, pages, playerCid: null, itemCid: 2002, cid: '2002' });
  assert.equal(ok.ok, true, 'list cid matching target should pass: ' + JSON.stringify(ok));
  const bad = runSelect({ reqPage: 2, urlP: 2, canonical: 'https://www.bilibili.com/video/BV17x411w7KC?p=2', stateCid: 2002, pages, playerCid: null, itemCid: 9999, cid: '2002' });
  assert.equal(bad.ok, false, 'auxiliary list cid mismatch should reject');
}

// 4) canonical without p must NOT be treated as first episode p=1.
//    Requesting page=2 with canonical lacking p: page ?p=2 matches, should NOT fail on canonical.
{
  const r = runSelect({ reqPage: 2, urlP: 2, canonical: 'https://www.bilibili.com/video/BV17x411w7KC', stateCid: 2002, pages, playerCid: 2002, cid: '2002' });
  assert.equal(r.ok, true, 'canonical without p should not be coerced to p=1: ' + JSON.stringify(r));
}

// 5) canonical WITH explicit p=1 while requesting page=2 must be rejected.
{
  const r = runSelect({ reqPage: 2, urlP: 2, canonical: 'https://www.bilibili.com/video/BV17x411w7KC?p=1', stateCid: 2002, pages, playerCid: 2002, cid: '2002' });
  assert.equal(r.ok, false, 'explicit canonical p=1 vs requested p=2 must reject');
  assert.equal(r.code, 'wrong-video');
}

// 6) page ?p= mismatch (requested 2, page 1) still rejected regardless of canonical.
{
  const r = runSelect({ reqPage: 2, urlP: 1, canonical: 'https://www.bilibili.com/video/BV17x411w7KC?p=2', stateCid: 2002, pages, playerCid: 2002, cid: '2002' });
  assert.equal(r.ok, false);
  assert.equal(r.code, 'wrong-video');
}

console.log('select_video.cjs PASS: 6 scenarios (baseline, explicit player cid conflict, list-cid fallback, canonical without p, explicit canonical p mismatch, page p mismatch)');
