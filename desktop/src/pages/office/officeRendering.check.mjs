// Isolated rendering of the actual Office page entry and separated picker/overlays.
// Run: node desktop/src/pages/office/officeRendering.check.mjs
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { build } from 'esbuild';

const require = createRequire(import.meta.url);
const compiled = await build({
  stdin: {
    contents: `export { OfficePage } from '../OfficePage.tsx';
      export { OfficeSessionPicker } from './OfficeSessionPicker.tsx';
      export { OfficeAttachmentOverlays } from './OfficeAttachmentOverlays.tsx';`,
    resolveDir: fileURLToPath(new URL('.', import.meta.url)),
    loader: 'ts',
  },
  bundle: true, write: false, platform: 'node', format: 'cjs',
  external: ['react', 'react/jsx-runtime', 'react-dom'],
  loader: { '.css': 'empty' }, logLevel: 'silent',
});
const module = { exports: {} };
new Function('require', 'module', 'exports', compiled.outputFiles[0].text)(require, module, module.exports);
const { OfficePage, OfficeSessionPicker, OfficeAttachmentOverlays } = module.exports;
const h = React.createElement;
const noop = () => {};
const noAsync = async () => {};
globalThis.window = { innerWidth: 1380, localStorage: { getItem: () => null, setItem: noop } };

try {
  const page = renderToStaticMarkup(h(OfficePage, {
    entered: true, bossName: 'Fixture Owner', members: [], messages: [], tasks: [], alerts: [],
    onSendMessage: noop, onLoadMore: noop, hasMoreMessages: false, onAckAlert: noop,
    onMemberAction: noop, onBindSession: async () => true, onUpdateMemberAvatar: noop,
    onUpdateMemberNick: noop, onTaskAction: noop, onJumpMemberPermanent: noop, onNotify: noop,
  }));
  assert.ok(page.includes('大厅'), 'real entry renders the current Office lobby');
  assert.ok(page.includes('office-stage') && page.includes('定时刷新'), 'real entry preserves conversation stage and fallback polling status');
  const snapshot = {
    agentId: 'fixture-member', name: 'Old picker snapshot', short: 'F', online: true,
    kind: 'local', activeSessionId: 'old-session', handoverInProgress: false,
    handoverToken: '', legacyMember: null, roomMember: null,
  };
  const live = { ...snapshot, name: 'Live member name', activeSessionId: 'current-session' };
  const group = { name: 'Fixture workspace', path: 'D:/fixture', sessions: [
    { title: 'Current session', sessionId: 'current-session' },
    { title: 'Candidate session', sessionId: 'candidate-session' },
  ]};
  const other = { name: 'Other workspace', path: 'D:/other', sessions: [
    { title: 'Cross workspace session', sessionId: 'cross-session' },
  ]};
  const activeRoom = { id: 'room-fixture', workspace_id: 'ws-fixture', name: 'Fixture', archived: false };
  const base = {
    pickerPresence: { present: true, value: snapshot, closing: false },
    pickerMode: 'handover', setPickerMode: noop, slotById: new Map([[live.agentId, live]]),
    activeRoom, membersLoadedRoom: activeRoom.id, bindSource: 'plugin-live',
    bindLoading: false, bindWorkspaces: [group], filteredBindWorkspaces: [group],
    otherBindWorkspaces: [other], bindError: '', bindSearch: '',
    setBindSearch: noop, bindExpanded: {}, setBindExpanded: noop, otherWsOpen: true, setOtherWsOpen: noop,
    bindingSessionId: null, setBindingSessionId: noop, gardenMediaSync: true, setGardenMediaSync: noop,
    syncBusy: false, setSyncBusy: noop, extPurpose: 'garden', setExtPurpose: noop,
    extBindings: { garden: '', media: '' }, setExtBindings: noop,
    loadMemberWorkspaces: noAsync, loadExtBindings: noAsync, closePicker: noop,
    handleHandoverSelect: noAsync, onBindSession: async () => true,
  };
  const picker = renderToStaticMarkup(h(OfficeSessionPicker, base));
  assert.ok(picker.includes('Live member name'));
  assert.ok(!picker.includes('Old picker snapshot'));
  assert.match(picker, /<button[^>]*disabled=""[^>]*>[^]*?Current session/);
  assert.match(picker, /<button[^>]*disabled=""[^>]*title="路径与当前群聊不一致：D:\/other"/);
  const stale = renderToStaticMarkup(h(OfficeSessionPicker, { ...base, membersLoadedRoom: 'room-other' }));
  assert.match(stale, /title="当前房间成员尚未加载完成"/);
  const overlays = renderToStaticMarkup(h(OfficeAttachmentOverlays, {
    lightboxPresence: { present: true, closing: false, value: { src: 'data:image/png;base64,AA==', path: 'D:/fixture.png', name: 'Fixture image' } },
    mdReaderPresence: { present: true, closing: true, value: { title: 'Fixture Markdown', subtitle: 'Synthetic', content: 'Synthetic content' } },
    closeLightbox: noop, closeMdReader: noop, onNotify: noop,
  }));
  assert.ok(overlays.includes('Fixture image') && overlays.includes('Fixture Markdown') && overlays.includes('Synthetic content'));
  assert.ok(overlays.includes('data-closing="true"'), 'overlay transition state remains wired');
  console.log('Office real page entry + split picker/overlay rendering, live slot and cross-workspace guard: PASS');
} finally {
  delete globalThis.window;
}
