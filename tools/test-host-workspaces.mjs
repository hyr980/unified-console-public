// Historical Node host regression reference; not a v2 runtime acceptance test.
// Resetregression for the three host workspace collectors (GPT review M8/M9/S2).
// Pure synthetic temp dirs + in-memory SQLite; touches no real host data.
// Run: node tools/test-host-workspaces.mjs
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import { fileURLToPath } from 'node:url';

const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'uc-host-ws-'));
const tmp = (name) => {
  const d = path.join(tmpRoot, name);
  fs.mkdirSync(d, { recursive: true });
  return d;
};
let passed = 0;
async function check(name, fn) {
  await fn();
  passed += 1;
  console.log('PASS', name);
}

try {
  // ── M8: DSH collector must still read workspace.json when sessions/ is absent ──
  await check('DSH M8: no sessions dir still lists zero-session workspace.json workspaces', async () => {
    const home = tmp('dsh-home');
    const dshRoot = path.join(home, '.dsh');
    fs.mkdirSync(path.join(dshRoot, 'storages'), { recursive: true });
    const wsPath = path.join(tmp('dsh-ws'), 'demo-project');
    fs.mkdirSync(wsPath, { recursive: true });
    fs.writeFileSync(
      path.join(dshRoot, 'storages', 'workspace.json'),
      JSON.stringify({
        global: { workspaceIds: ['w1'], archivedSessionIds: [] },
        tables: {
          workspaces: { w1: { title: 'Demo', defaultEnvironmentId: 'e1' } },
          environments: { e1: { resources: [{ kind: 'dir', path: wsPath }], updatedAt: '2026-12-29T00:00:00Z' } },
        },
      }),
    );
    // No ~/.dsh/sessions directory at all.
    const prevUP = process.env.USERPROFILE;
    const prevHome = process.env.HOME;
    const prevSessions = process.env.DSH_SESSIONS_DIR;
    process.env.USERPROFILE = home;
    process.env.HOME = home;
    delete process.env.DSH_SESSIONS_DIR;
    try {
      const mod = await import(`file://${path.join(repo, 'host', 'plugin', 'lib', 'workspaces.mjs').replace(/\\/g, '/')}?t=${Date.now()}`);
      const groups = mod.collectDshWorkspaces();
      assert.equal(groups.length, 1, `expected 1 workspace, got ${JSON.stringify(groups)}`);
      assert.equal(groups[0].name, 'Demo');
      assert.equal(groups[0].sessions.length, 0);
    } finally {
      if (prevUP === undefined) delete process.env.USERPROFILE; else process.env.USERPROFILE = prevUP;
      if (prevHome === undefined) delete process.env.HOME; else process.env.HOME = prevHome;
      if (prevSessions === undefined) delete process.env.DSH_SESSIONS_DIR; else process.env.DSH_SESSIONS_DIR = prevSessions;
    }
  });

  // ── M9: Codex collector must tolerate an old projects table lacking `metadata` ──
  await check('Codex M9: projects table without metadata column still returns projects', async () => {
    const codexHome = tmp('codex-home');
    const db = new DatabaseSync(path.join(codexHome, 'state_5.sqlite'));
    db.exec(`
      CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT, position INTEGER, updated_at_ms INTEGER);
      CREATE TABLE project_roots (project_id TEXT, path TEXT, position INTEGER);
      CREATE TABLE threads (id TEXT PRIMARY KEY, name TEXT, title TEXT, first_user_message TEXT, cwd TEXT, project_id TEXT,
        updated_at_ms INTEGER, created_at_ms INTEGER, updated_at INTEGER, created_at INTEGER, archived INTEGER DEFAULT 0, attached_thread_parent_id TEXT DEFAULT '');
    `);
    const zeroPath = path.join(tmp('codex-projects'), 'zero-session-project');
    fs.mkdirSync(zeroPath, { recursive: true });
    db.prepare('INSERT INTO projects (id, name, position, updated_at_ms) VALUES (?,?,?,?)').run('p1', 'Zero Session', 0, 1000);
    db.prepare('INSERT INTO project_roots (project_id, path, position) VALUES (?,?,?)').run('p1', zeroPath, 0);
    db.close();
    const mod = await import(`file://${path.join(repo, 'host', 'legacy-node-codex', 'lib', 'workspaces.mjs').replace(/\\/g, '/')}?t=${Date.now()}`);
    const groups = mod.collectCodexWorkspaces(codexHome);
    assert.equal(groups.length, 1, `zero-session project must survive: ${JSON.stringify(groups)}`);
    assert.equal(groups[0].name, 'Zero Session');
    assert.equal(groups[0].path, zeroPath);
    assert.equal(groups[0].sessions.length, 0);
  });

  // ── M9b: full modern schema still works (regression) ──
  await check('Codex M9b: modern schema with metadata + session attribution still works', async () => {
    const codexHome = tmp('codex-home2');
    const db = new DatabaseSync(path.join(codexHome, 'state_5.sqlite'));
    db.exec(`
      CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT, metadata TEXT, position INTEGER, updated_at_ms INTEGER);
      CREATE TABLE project_roots (project_id TEXT, path TEXT, position INTEGER);
      CREATE TABLE threads (id TEXT PRIMARY KEY, name TEXT, title TEXT, first_user_message TEXT, cwd TEXT, project_id TEXT,
        updated_at_ms INTEGER, created_at_ms INTEGER, updated_at INTEGER, created_at INTEGER, archived INTEGER DEFAULT 0, attached_thread_parent_id TEXT DEFAULT '');
    `);
    const p = path.join(tmp('codex-projects2'), 'proj');
    fs.mkdirSync(p, { recursive: true });
    db.prepare('INSERT INTO projects (id, name, metadata, position, updated_at_ms) VALUES (?,?,?,?,?)').run('p1', 'Proj', '{"codex.localProjectId":"legacy1"}', 0, 2000);
    db.prepare('INSERT INTO project_roots (project_id, path, position) VALUES (?,?,?)').run('p1', p, 0);
    db.prepare('INSERT INTO threads (id, name, cwd, project_id, updated_at_ms, created_at_ms) VALUES (?,?,?,?,?,?)').run('t1', 'Session One', p, 'p1', 3000, 2500);
    db.close();
    const mod = await import(`file://${path.join(repo, 'host', 'legacy-node-codex', 'lib', 'workspaces.mjs').replace(/\\/g, '/')}?t=${Date.now()}`);
    const groups = mod.collectCodexWorkspaces(codexHome);
    assert.equal(groups.length, 1);
    assert.equal(groups[0].sessions.length, 1);
    assert.equal(groups[0].sessions[0].sessionId, 't1');
  });

  // ── S2: Antigravity must not let 300 newer sessions hide an older project,
  //        and must merge path variants (slash/trailing separator/case). ──
  await check('Antigravity S2: old project survives >300 newer sessions and path variants merge', async () => {
    const dbFile = path.join(tmp('agy-db'), 'conversation_summaries.db');
    const db = new DatabaseSync(dbFile);
    db.exec(`
      CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, title TEXT, workspace_uris TEXT,
        last_modified_time TEXT, last_user_input_time TEXT, parent_conversation_id TEXT DEFAULT '', killed INTEGER DEFAULT 0);
      CREATE TABLE conversations_fts (conversation_id TEXT, archived INTEGER DEFAULT 0);
    `);
    const oldDir = path.join(tmp('agy-old'), 'old-project');
    fs.mkdirSync(oldDir, { recursive: true });
    const newDir = path.join(tmp('agy-new'), 'busy-project');
    fs.mkdirSync(newDir, { recursive: true });
    const uri = (p) => 'file:///' + p.replace(/\\/g, '/');
    const insert = db.prepare('INSERT INTO conversation_summaries (conversation_id, title, workspace_uris, last_modified_time, last_user_input_time) VALUES (?,?,?,?,?)');
    // One old session for old-project, then 320 newer sessions for busy-project.
    insert.run('old-1', 'Old session', JSON.stringify([uri(oldDir)]), '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
    for (let i = 0; i < 320; i++) {
      const ts = new Date(Date.UTC(2026, 11, 29, 0, 0, i)).toISOString();
      insert.run(`new-${i}`, `New ${i}`, JSON.stringify([uri(newDir)]), ts, ts);
    }
    // Path variants of the same busy project: forward slashes + trailing slash + uppercase drive letter (scheme stays lowercase).
    const variant = 'file:///' + newDir.replace(/\\/g, '/').toUpperCase() + '/';
    insert.run('variant-1', 'Variant session', JSON.stringify([variant]), '2026-12-29T01:00:00Z', '2026-12-29T01:00:00Z');
    db.close();
    const prev = process.env.ANTIGRAVITY_SUMMARIES_DB;
    process.env.ANTIGRAVITY_SUMMARIES_DB = dbFile;
    try {
      const mod = await import(`file://${path.join(repo, 'host', 'legacy-node-antigravity', 'lib', 'workspaces.mjs').replace(/\\/g, '/')}?t=${Date.now()}`);
      const groups = mod.collectAntigravityWorkspaces();
      assert.ok(groups.length >= 2, `old-project must survive >300 newer sessions: ${groups.map((g) => g.path)}`);
      assert.ok(groups.some((g) => g.path.toLowerCase() === oldDir.toLowerCase()), `old project missing: ${groups.map((g) => g.path)}`);
      const busy = groups.filter((g) => g.path.toLowerCase().replace(/[\\/]+$/, '') === newDir.toLowerCase());
      assert.equal(busy.length, 1, `path variants must merge into one group: ${JSON.stringify(groups.map((g) => g.path))}`);
      assert.ok(busy[0].sessions.length <= 300, `per-workspace sessions should stay bounded: ${busy[0].sessions.length}`);
      // 320 new + 1 variant -> top 300 newest includes variant-1
      assert.ok(busy[0].sessions.some((s) => s.sessionId === 'variant-1'));
    } finally {
      if (prev === undefined) delete process.env.ANTIGRAVITY_SUMMARIES_DB; else process.env.ANTIGRAVITY_SUMMARIES_DB = prev;
    }
  });

  console.log(`\ntest-host-workspaces: ${passed} passed`);
} finally {
  try { fs.rmSync(tmpRoot, { recursive: true, force: true }); } catch { /* ignore */ }
}
