// 离线验证 inbound.js（固定只读入站采集脚本）：不依赖 jsdom / 不触网 / 不加载远程资源。
// 用极简假 DOM + 选择器求值器，覆盖 inbound.js 用到的选择器子集：复合选择器（tag/.class/[attr]/[attr="v"]，空白分隔 = 后代）。
// 运行：node rust/crates/console-media/tests/inbound_dom.cjs
const fs = require('fs');
const path = require('path');
const assert = require('node:assert/strict');
const src = fs.readFileSync(path.join(__dirname, '../src/inbound.js'), 'utf8');

class El {
  constructor(tag, attrs = {}, text = '') { this.tagName = tag.toUpperCase(); this.attrs = attrs; this.children = []; this._text = text; this.shadowRoot = null; }
  get textContent() { return this._text + this.children.map(c => c.textContent).join(''); }
  get className() { return this.attrs.class || ''; }
  getAttribute(k) { return Object.prototype.hasOwnProperty.call(this.attrs, k) ? String(this.attrs[k]) : null; }
  append(...kids) { for (const k of kids) this.children.push(k); return this; }
  attachShadow() { this.shadowRoot = new El('shadow'); return this.shadowRoot; }
  matches(sel) {
    const parts = sel.match(/(^[a-zA-Z][\w-]*)|(\.[\w-]+)|(\[[^\]]+\])|(^#[\w-]+)/g) || [];
    if (parts.join('') !== sel) throw new Error('unsupported selector token: ' + sel);
    for (const p of parts) {
      if (p.startsWith('.')) { if (!this.className.split(/\s+/).includes(p.slice(1))) return false; }
      else if (p.startsWith('#')) { if (this.getAttribute('id') !== p.slice(1)) return false; }
      else if (p.startsWith('[')) {
        const m = p.match(/^\[([\w-]+)(?:="([^"]*)")?\]$/);
        if (!m) throw new Error('unsupported attr selector: ' + p);
        const v = this.getAttribute(m[1]);
        if (m[2] === undefined) { if (v === null) return false; } else if (v !== m[2]) return false;
      } else if (this.tagName !== p.toUpperCase()) return false;
    }
    return true;
  }
  descendants(out = []) { for (const c of this.children) { out.push(c); c.descendants(out); } return out; }
  querySelectorAll(sel) {
    // 支持逗号分组：每组的后代复合选择器分别求值，合并去重（保持文档顺序）。
    const out = [];
    for (const group of sel.split(',')) {
      const g = group.trim();
      if (!g) continue;
      let candidates = [this];
      for (const part of g.split(/\s+/)) {
        const next = [];
        for (const root of candidates) for (const d of root.descendants()) if (d.matches(part) && !next.includes(d)) next.push(d);
        candidates = next;
      }
      for (const c of candidates) if (!out.includes(c)) out.push(c);
    }
    // 文档顺序（按在树中的先序）
    const order = this.descendants();
    return out.sort((a, b) => order.indexOf(a) - order.indexOf(b));
  }
  querySelector(sel) { return this.querySelectorAll(sel)[0] || null; }
}

function run(platform, scope, account, selfAccount, doc, location) {
  const fn = new Function('platform', 'scope', 'account', 'selfAccount', 'document', 'location',
    'return (async () => { ' + src + '\n})()');
  return fn(platform, scope, account, selfAccount, doc, location);
}
const loc = (url) => { const u = new URL(url); return { origin: u.origin, protocol: u.protocol, hostname: u.hostname, pathname: u.pathname }; };
const el = (tag, attrs, text, ...kids) => new El(tag, attrs || {}, text || '').append(...kids);
const doc = (...kids) => new El('html').append(...kids);
const NOW = 1_800_000_000_000;
const NOW_S = Math.floor(NOW / 1000);

(async () => {
  let n = 0;

  // ── 1. B 站私信/群聊页：dm 含自发 via phone；群「@ 本账号」只认明确标记；自发消息不算 @
  {
    const msg1 = el('div', { 'data-msg-id': 'm1', 'data-sender-id': 'wl', 'data-ts': String(NOW - 1000) }, '', el('span', { class: 'msg-text' }, '在吗'));
    const msg2 = el('div', { 'data-msg-id': 'm2', 'data-sender-id': '10001', 'data-ts': String(NOW), 'data-from-self': '1', 'data-client': 'phone' }, '', el('span', { class: 'msg-text' }, '我在手机回了'));
    const panel = el('div', { class: 'chat-container', 'data-user-id': 'c1' }, '', msg1, msg2);
    const grp1 = el('div', { 'data-msg-id': 'gm1', 'data-sender-id': 'u1', 'data-ts': String(NOW) }, '', el('span', { class: 'msg-text' }, '@本账号 hi'), el('i', { 'data-mention-id': '10001' }));
    const grp2 = el('div', { 'data-msg-id': 'gm2', 'data-sender-id': '10001', 'data-ts': String(NOW), 'data-from-self': '1', 'data-mentions-account': '1' }, '', el('span', { class: 'msg-text' }, '@自己'));
    const grp3 = el('div', { 'data-msg-id': 'gm3', 'data-sender-id': 'u2', 'data-ts': String(NOW) }, '', el('span', { class: 'msg-text' }, '@全体成员'));
    const grpPanel = el('div', { class: 'chat-container', 'data-group-id': 'g1' }, '', grp1, grp2, grp3);
    const r = await run('bili', 'messages', '10001', '10001', doc(panel, grpPanel), loc('https://message.bilibili.com/'));
    assert.equal(r.ok, true, JSON.stringify(r));
    assert.equal(r.scriptId, 'uc-inbound-collect-v1');
    const recs = r.data.records;
    const dm = recs.filter(x => x.record === 'dm');
    const grp = recs.filter(x => x.record === 'group');
    assert.equal(dm.length, 2, JSON.stringify(dm));
    assert.equal(dm[0].conversation_id, 'c1'); assert.equal(dm[0].from_self, false); assert.equal(dm[0].sender_name, '', '不返回昵称');
    assert.equal(dm[1].from_self, true); assert.equal(dm[1].via_phone, true, '手机端自发 → via_phone'); assert.equal(dm[1].sender_id, '10001');
    assert.equal(grp.length, 3);
    assert.equal(grp[0].mentions_account, true, '明确 @ 本账号（data-mention-id）');
    assert.equal(grp[1].mentions_account, false, '自发消息即使标了 @ 也不算 @ 本账号');
    assert.equal(grp[2].mentions_account, false, '@全体 不算 @ 本账号');
    n++;
  }

  // ── 2. 越权来源：非平台页面 → 拒绝（不采集）
  {
    for (const url of ['https://example.org/', 'https://evil.bilibili.com/', 'http://www.bilibili.com/', 'https://www.bilibili.com:8443/', 'http://localhost:9000/']) {
      const r = await run('bili', 'messages', '10001', '10001', doc(), loc(url));
      assert.equal(r.ok, false, url + ' ' + JSON.stringify(r));
      assert.equal(r.code, 'inbound-wrong-page-origin');
    }
    const rd = await run('douyin', 'messages', 'dy-7001', 'dy-7001', doc(), loc('https://www.bilibili.com/'));
    assert.equal(rd.ok, false, '抖音脚本不接受 B 站页面');
    n++;
  }

  // ── 3. 抖音私信/群聊面板（data-e2e=chat-panel + data-user-id/data-group-id）
  {
    const m = el('div', { 'data-msg-id': 'dm-1', 'data-sender-id': 'u9', 'data-ts': String(NOW) }, '', el('span', { 'data-e2e': 'msg-text' }, '抖音私信'));
    const panel = el('div', { 'data-e2e': 'chat-panel', 'data-user-id': 'dy-c1' }, '', m);
    const g = el('div', { 'data-msg-id': 'gm-1', 'data-sender-id': 'u8', 'data-ts': String(NOW), 'data-mentions-account': '1' }, '', el('span', { 'data-e2e': 'msg-text' }, '@本账号'));
    const gp = el('div', { 'data-e2e': 'chat-panel', 'data-group-id': 'dy-g1' }, '', g);
    const r = await run('douyin', 'messages', 'dy-7001', 'dy-7001', doc(panel, gp), loc('https://www.douyin.com/im'));
    assert.equal(r.ok, true, JSON.stringify(r));
    assert.equal(r.data.records.length, 2, JSON.stringify(r.data.records));
    assert.equal(r.data.records[0].conversation_id, 'dy-c1');
    assert.equal(r.data.records[1].mentions_account, true);
    n++;
  }

  // ── 4. 评论采集：B 站作品页一级评论（data-comment-id + data-author-id，ctime 秒 → ms），不是作品页不采评论
  {
    const c1 = el('div', { 'data-comment-id': 'cm1', 'data-author-id': 'u2', 'data-ctime': String(NOW_S - 10) }, '', el('span', { class: 'comment-text' }, '来评'), el('i', { 'data-mention-id': 'alpha' }));
    const r = await run('bili', 'messages', '10001', '10001', doc(el('div', {}, '', c1)), loc('https://www.bilibili.com/video/BV1xx411c7mD'));
    const cs = r.data.records.filter(x => x.record === 'comment');
    assert.equal(cs.length, 1, JSON.stringify(r));
    assert.equal(cs[0].work_id, 'BV1xx411c7mD'); assert.equal(cs[0].comment_id, 'cm1'); assert.equal(cs[0].author_id, 'u2');
    assert.equal(cs[0].ts_ms, (NOW_S - 10) * 1000, '秒级 ctime 应转毫秒');
    assert.deepEqual(cs[0].mentions, ['alpha']);
    // 非作品页 → 不采评论
    const r2 = await run('bili', 'messages', '10001', '10001', doc(el('div', {}, '', c1)), loc('https://www.bilibili.com/'));
    assert.equal(r2.data.records.filter(x => x.record === 'comment').length, 0);
    n++;
  }

  // ── 5. 审核回读：创作中心稿件行 → review 记录（标题、状态、原因、https 链接、发布时间）；非创作中心页拒绝
  {
    const row = el('div', { 'data-task-id': 'ct-bili-1', 'data-review-status': 'returned', 'data-observed-ms': String(NOW), 'data-platform-url': 'https://member.bilibili.com/x', 'data-published-at': '0' }, '',
      el('span', { 'data-field': 'title' }, '合成审核回读投稿'), el('span', { 'data-field': 'reason' }, '封面不清晰'));
    const r = await run('bili', 'reviews', 'creator', null, doc(row), loc('https://member.bilibili.com/platform/upload-manager/article'));
    assert.equal(r.ok, true, JSON.stringify(r));
    const rv = r.data.records;
    assert.equal(rv.length, 1, JSON.stringify(rv));
    assert.equal(rv[0].record, 'review'); assert.equal(rv[0].task_id, 'ct-bili-1'); assert.equal(rv[0].status, 'returned');
    assert.equal(rv[0].title, '合成审核回读投稿'); assert.equal(rv[0].reason, '封面不清晰'); assert.equal(rv[0].published_at, null, '0 → null');
    // 非创作中心页 → 拒绝
    const bad = await run('bili', 'reviews', 'creator', null, doc(row), loc('https://www.bilibili.com/'));
    assert.equal(bad.ok, false); assert.equal(bad.code, 'review-page-required');
    const bad2 = await run('douyin', 'reviews', 'creator', null, doc(row), loc('https://www.bilibili.com/'));
    assert.equal(bad2.ok, false, '抖音审核回读不接受 B 站创作中心页');
    n++;
  }

  // ── 6. 只读：脚本不含点击/发送/提交/写请求（仅允许两个固定只读 B 站官方 GET 接口）
  {
    for (const banned of ['.click(', 'submit(', 'XMLHttpRequest', 'dispatchEvent', 'localStorage', 'window.open', 'send(', "method:"]) {
      assert.equal(src.includes(banned), false, 'inbound.js 不应包含：' + banned);
    }
    const fetches = [...src.matchAll(/fetch\('([^']+)'/g)].map(m => m[1]);
    assert.ok(fetches.every(u => u.startsWith('https://api.vc.bilibili.com/session_svr/') || u.startsWith('https://api.bilibili.com/x/msgfeed/')), '仅允许固定 B 站只读消息接口：' + JSON.stringify(fetches));
    assert.ok(src.includes('uc-inbound-collect-v1'));
    n++;
  }

  // ── 7. 未知 scope → 拒绝；缺时间戳/稳定 ID 的消息跳过（不让 Rust 端收到废记录）
  {
    const r = await run('bili', 'unknown', '10001', null, doc(), loc('https://www.bilibili.com/'));
    assert.equal(r.ok, false); assert.equal(r.code, 'inbound-scope-unknown');
    const noTs = el('div', { 'data-msg-id': 'x1', 'data-sender-id': 'wl' }, '', el('span', { class: 'msg-text' }, '没时间'));
    const noMid = el('div', { 'data-sender-id': 'wl', 'data-ts': String(NOW) }, '', el('span', { class: 'msg-text' }, '没ID'));
    const r2 = await run('bili', 'messages', '10001', '10001', doc(el('div', { class: 'chat-container', 'data-user-id': 'c1' }, '', noTs, noMid)), loc('https://message.bilibili.com/'));
    assert.equal(r2.ok, true); assert.equal(r2.data.records.length, 0, JSON.stringify(r2.data.records));
    n++;
  }

  // ── 8. 真实 B 站评论页结构（2026-12-28 在隔离 Chrome 的真实已登录页只读核对）：
  //    <bili-comments>.shadowRoot → bili-comment-thread-renderer.shadowRoot → bili-comment-renderer.shadowRoot；
  //    ID=renderer[id]（base36），作者 #user-name[data-user-profile-id]，时间 #pubdate 本地化文本，正文 bili-rich-text.shadowRoot p。
  {
    const mkComment = (id, uid, pubText, bodyText) => {
      const renderer = el('bili-comment-renderer', { id });
      const rsr = renderer.attachShadow();
      const userInfo = el('bili-comment-user-info');
      const usr = userInfo.attachShadow();
      usr.append(el('div', { id: 'user-name', 'data-user-profile-id': uid }, '昵称不采信'));
      const actions = el('bili-comment-action-buttons-renderer');
      const asr = actions.attachShadow();
      asr.append(el('div', { id: 'pubdate' }, pubText));
      const rich = el('bili-rich-text');
      const rsh = rich.attachShadow();
      rsh.append(el('p', {}, bodyText));
      rsr.append(userInfo, actions, rich);
      const thr = el('bili-comment-thread-renderer');
      const tsr = thr.attachShadow();
      tsr.append(renderer);
      return thr;
    };
    const host = el('bili-comments');
    const sr = host.attachShadow();
    sr.append(mkComment('3o4x9ab', '123456789', '2026-12-28 02:50', '合成评论一'), mkComment('3o4x9ac', '987654321', '9分钟前', '合成评论二'));
    // 只有作品 bvid === 当前 URL 且 owner.mid === 当前账号（自家作品）才采集
    globalThis.__INITIAL_STATE__ = { videoData: { bvid: 'BV1xx411c7mD', owner: { mid: 10001 } } };
    const r = await run('bili', 'messages', '10001', '10001', doc(el('div', {}, '', host)), loc('https://www.bilibili.com/video/BV1xx411c7mD'));
    assert.equal(r.ok, true, JSON.stringify(r));
    const cs = r.data.records.filter(x => x.record === 'comment');
    assert.equal(cs.length, 2, JSON.stringify(r.data.records));
    assert.equal(cs[0].work_id, 'BV1xx411c7mD');
    assert.equal(cs[0].comment_id, '3o4x9ab');
    assert.equal(cs[0].author_id, '123456789');
    assert.equal(cs[0].author_name, '', '不返回昵称');
    assert.equal(cs[0].ts_ms, Date.UTC(2026, 11, 28, 2, 50) - 8 * 3600000, '页面上的北京时间文本 → 毫秒时间戳');
    assert.equal(cs[0].text, '合成评论一');
    assert.deepEqual(cs[0].mentions, [], '真实页面不臆造 @ 标记');
    assert.ok(Math.abs(cs[1].ts_ms - (Date.now() - 9 * 60000)) < 5000, '相对时间「9分钟前」按当前时刻换算');
    // SPA 切到别人视频但 __INITIAL_STATE__ 仍残留旧自家 bvid → 绝不采评论
    globalThis.__INITIAL_STATE__ = { videoData: { bvid: 'BV1OLDSELF01', owner: { mid: 10001 } } };
    const rStale = await run('bili', 'messages', '10001', '10001', doc(el('div', {}, '', host)), loc('https://www.bilibili.com/video/BV1xx411c7mD'));
    assert.equal(rStale.data.records.filter(x => x.record === 'comment').length, 0, 'SPA 残留旧自家 bvid 必须拒采');
    // 别人作品（owner.mid !== selfUid）或缺少作者归属证据 → 绝不采评论
    globalThis.__INITIAL_STATE__ = { videoData: { bvid: 'BV1xx411c7mD', owner: { mid: 99999 } } };
    const rOther = await run('bili', 'messages', '10001', '10001', doc(el('div', {}, '', host)), loc('https://www.bilibili.com/video/BV1xx411c7mD'));
    assert.equal(rOther.data.records.filter(x => x.record === 'comment').length, 0, '别人 B 站作品绝不误采评论');
    delete globalThis.__INITIAL_STATE__;
    const rUnknown = await run('bili', 'messages', '10001', '10001', doc(el('div', {}, '', host)), loc('https://www.bilibili.com/video/BV1xx411c7mD'));
    assert.equal(rUnknown.data.records.filter(x => x.record === 'comment').length, 0, '缺作者归属证据时不采评论');
    // 抖音页面不扫 B 站 shadow 结构
    const rd = await run('douyin', 'messages', 'dy-7001', 'dy-7001', doc(el('div', {}, '', host)), loc('https://www.douyin.com/video/1234567890123'));
    assert.equal(rd.ok, true);
    assert.equal(rd.data.records.filter(x => x.record === 'comment').length, 0);
    n++;
  }

  // ── 9. 真实 B 站私信页结构（message.bilibili.com，2026-12-28 真实已登录页只读核对）：
  //    激活会话 [data-id="contact_<uid>"]（class 含 SessionItem + SessionItemIsActive）；聊天窗 _ChatContent_ > _MessageList_；
  //    时间分隔与消息可在同一行（行内 _Msg__Time_ 文字）；消息节点 [data-msg-key]；自己发的行 class 含 _MsgIsMe_。
  {
    const mkRow = (cls, key, text, timeText) => {
      const row = el('div', { class: cls });
      if (timeText) row.append(el('div', { class: '_Msg__Time_o7f0t_25' }, timeText));
      if (key) {
        const content = el('div', { class: '_Msg__Content_o7f0t_12', 'data-content-type': 'text', 'data-msg-key': key });
        content.append(el('div', { class: '_MsgText_igf38_1' }, text));
        row.append(content);
      }
      return row;
    };
    const list = el('div', { class: '_MessageList_1vip7_1' });
    list.append(
      mkRow('_Msg_o7f0t_1', '9000000000000000001', '旧消息一', '2026-12-27 10:00'),
      mkRow('_Msg_o7f0t_1 _MsgIsMe_o7f0t_9', '9000000000000000002', '我的回复', null),
      mkRow('_Msg_o7f0t_1', '9000000000000000003', '新消息', '2026-12-28 02:40'),
      mkRow('_Msg_o7f0t_1 _MsgIsMe_o7f0t_9', '9000000000000000004', '我刚发的', null),
    );
    const cc = el('div', { class: '_ChatContent_1lacc_58' }, '', list);
    const active = el('div', { class: '_SessionItem_t04g4_1 _SessionItemIsActive_t04g4_10', 'data-id': 'contact_123456789' });
    const inactive = el('div', { class: '_SessionItem_t04g4_1', 'data-id': 'contact_987654321' });
    const r = await run('bili', 'messages', '10001', '10001', doc(active, inactive, cc), loc('https://message.bilibili.com/'));
    assert.equal(r.ok, true, JSON.stringify(r));
    const dm = r.data.records.filter(x => x.record === 'dm');
    assert.equal(dm.length, 4, JSON.stringify(r.data.records));
    assert.equal(dm[0].conversation_id, '123456789', '真实 B 站私信：conversation_id 取 contact_ 后的纯数字 UID（与 DM 对方 sender_id 一致，对齐 assigned.rs 的 DM 语义）');
    assert.equal(dm[0].message_id, '9000000000000000001');
    assert.equal(dm[0].sender_id, '123456789', '对方发来 → sender = 会话 contact_ 后的 uid');
    assert.equal(dm[0].from_self, false);
    assert.equal(dm[0].sender_name, '');
    assert.equal(dm[0].ts_ms, Date.UTC(2026, 11, 27, 10, 0) - 8 * 3600000);
    assert.equal(dm[0].text, '旧消息一');
    assert.equal(dm[1].from_self, true);
    assert.equal(dm[1].sender_id, '10001', '自己发 → sender = 当前账号');
    assert.equal(dm[1].via_phone, false, '真实页面无法判定手机端，不臆造');
    assert.equal(dm[1].ts_ms, dm[0].ts_ms, '同一时间分组下沿用最近的时间分隔');
    assert.equal(dm[2].ts_ms, Date.UTC(2026, 11, 28, 2, 40) - 8 * 3600000, '遇到新的时间分隔行后更新');
    assert.equal(dm[3].ts_ms, dm[2].ts_ms);
    assert.deepEqual(dm[0].mentions, []);
    // 没有激活会话（或激活的不是 contact_ 私信）→ 不采私信（不靠猜）
    const r2 = await run('bili', 'messages', '10001', '10001', doc(active, cc), loc('https://message.bilibili.com/'));
    assert.equal(r2.ok, true);
    // 无激活项时：只有列表无 IsActive → 不应采集
    const active2 = el('div', { class: '_SessionItem_t04g4_1', 'data-id': 'contact_123456789' });
    const r3 = await run('bili', 'messages', '10001', '10001', doc(active2, cc), loc('https://message.bilibili.com/'));
    assert.equal(r3.data.records.length, 0, '没有激活会话时不采私信：' + JSON.stringify(r3.data.records));
    // 群聊前缀（非 contact_）不在此路径猜
    const active3 = el('div', { class: '_SessionItem_t04g4_1 _SessionItemIsActive_t04g4_10', 'data-id': 'group_123456' });
    const r4 = await run('bili', 'messages', '10001', '10001', doc(active3, cc), loc('https://message.bilibili.com/'));
    assert.equal(r4.data.records.length, 0, '真实页面非 contact_ 会话跳过：' + JSON.stringify(r4.data.records));
    // contact_ 后缀不是纯数字（异常/伪装）→ 跳过不猜
    const active4 = el('div', { class: '_SessionItem_t04g4_1 _SessionItemIsActive_t04g4_10', 'data-id': 'contact_abc123' });
    const r5 = await run('bili', 'messages', '10001', '10001', doc(active4, cc), loc('https://message.bilibili.com/'));
    assert.equal(r5.data.records.length, 0, 'contact_ 后缀非纯数字跳过：' + JSON.stringify(r5.data.records));
    // contact_ 后缀过短（<3 位）→ 跳过
    const active5 = el('div', { class: '_SessionItem_t04g4_1 _SessionItemIsActive_t04g4_10', 'data-id': 'contact_12' });
    const r6 = await run('bili', 'messages', '10001', '10001', doc(active5, cc), loc('https://message.bilibili.com/'));
    assert.equal(r6.data.records.length, 0, 'contact_ 后缀过短跳过：' + JSON.stringify(r6.data.records));
    n++;
  }

  // 10) 真实抖音作品页评论区：__reactFiber$.return.memoizedProps.commentInfo（仅自家作品、只采一级 replyId==="0"，忽略别人作品/二级回复/混入自身链接/RENDER_DATA 首个 uid 撞车）
  {
    const mkItem = (commentInfo, awemeInfo) => {
      const item = el('div', { 'data-e2e': 'comment-item' }, 'DOM展示文本');
      item['__reactFiber$test'] = { return: { memoizedProps: { commentInfo }, return: awemeInfo ? { memoizedProps: { awemeInfo } } : null } };
      return item;
    };
    const ownAweme = { awemeId: '7450000000000009999', authorInfo: { secUid: 'MS4wLjABAAAA_SELF_0001', uid: '111222333' } };
    const staleOwnAweme = { awemeId: '7450000000000001111', authorInfo: { secUid: 'MS4wLjABAAAA_SELF_0001', uid: '111222333' } };
    const otherAweme = { awemeId: '7724732222946807050', authorInfo: { secUid: 'MS4wLjABAAAA_OTHER_999', uid: '999888777' } };
    const c1 = mkItem({ cid: '7450000000000000001', user: { uid: '99887766' }, createTime: 1798390000, text: '一级评论正文', replyId: '0' }, ownAweme);
    const c2 = mkItem({ cid: '7450000000000000002', user: { uid: '88776655' }, createTime: 1798390060, text: '二级回复应跳过', replyId: '7450000000000000001' }, ownAweme);
    const c3 = el('div', { 'data-e2e': 'comment-item' }, '无fiber安全跳过');
    const r = await run('douyin', 'messages', 'MS4wLjABAAAA_SELF_0001', 'MS4wLjABAAAA_SELF_0001', doc(c1, c2, c3), loc('https://www.douyin.com/video/7450000000000009999'));
    assert.equal(r.ok, true, JSON.stringify(r));
    const cm = r.data.records.filter(x => x.record === 'comment');
    assert.equal(cm.length, 1, '自家作品只采一级评论，跳过二级回复和无 fiber 节点：' + JSON.stringify(cm));
    assert.equal(cm[0].work_id, '7450000000000009999');
    assert.equal(cm[0].comment_id, '7450000000000000001');
    assert.equal(cm[0].author_id, '99887766');
    assert.equal(cm[0].ts_ms, 1798390000 * 1000);
    assert.equal(cm[0].text, '一级评论正文');
    // 别人作品，即使 video-detail 容器里混有当前用户的 /user/MS4w... 头像链接、且 RENDER_DATA 首个 uid 撞车作者 uid，仍必须拒采！
    const o1 = mkItem({ cid: '7450000000000000003', user: { uid: '99887766' }, createTime: 1798390100, text: '别人视频路人评论', replyId: '0' }, otherAweme);
    const pollutedDetail = el('div', { 'data-e2e': 'video-detail' }, '', el('a', { href: '/user/MS4wLjABAAAA_SELF_0001' }, '自己头像'), o1);
    const fakeDoc = doc(pollutedDetail);
    fakeDoc.getElementById = (id) => id === 'RENDER_DATA' ? { textContent: encodeURIComponent(JSON.stringify({ first: { uid: '999888777' } })) } : null;
    const rOther = await run('douyin', 'messages', 'MS4wLjABAAAA_SELF_0001', 'MS4wLjABAAAA_SELF_0001', fakeDoc, loc('https://www.douyin.com/video/7724732222946807050'));
    assert.equal(rOther.data.records.filter(x => x.record === 'comment').length, 0, '别人抖音作品（哪怕混入自身链接与 RENDER_DATA uid 撞车）绝不误采评论');
    // SPA 残留旧自家 awemeId !== 当前 URL → 必须拒采
    const s1 = mkItem({ cid: '7450000000000000005', user: { uid: '99887766' }, createTime: 1798390150, text: 'SPA 残留旧作品', replyId: '0' }, staleOwnAweme);
    const rStale = await run('douyin', 'messages', 'MS4wLjABAAAA_SELF_0001', 'MS4wLjABAAAA_SELF_0001', doc(s1), loc('https://www.douyin.com/video/7724732222946807050'));
    assert.equal(rStale.data.records.filter(x => x.record === 'comment').length, 0, 'SPA 残留旧自家 awemeId 必须拒采');
    // 缺少作者归属证据 → 绝不采集
    const u1 = mkItem({ cid: '7450000000000000004', user: { uid: '99887766' }, createTime: 1798390200, text: '归属不明评论', replyId: '0' }, null);
    const rUnk = await run('douyin', 'messages', 'MS4wLjABAAAA_SELF_0001', 'MS4wLjABAAAA_SELF_0001', doc(u1), loc('https://www.douyin.com/video/7724732222946807050'));
    assert.equal(rUnk.data.records.filter(x => x.record === 'comment').length, 0, '抖音缺作者归属证据时不采评论');
    n++;
  }

  // 11）真实抖音私信：__reactFiber$ 上游 memoizedProps.message（只认 sender===selfUid 判方向，放行 aweType=700 真实文本私信、跳过 aweType=701 系统/撤回行，conversation_id 规范化为对端纯数字 UID）
  {
    const mkMsg = (serverId, message) => {
      const node = el('div', { 'data-message-server-id': serverId }, 'DOM文本');
      node['__reactFiber$test'] = { return: { return: { return: { memoizedProps: { message } } } } };
      return node;
    };
    const t0 = new Date(1798395000123);
    const t1 = new Date(1798395060456);
    const mPeer = mkMsg('7500000000000000001', { serverId: '7500000000000000001', conversationId: '0:1:111222333:444555666', conversationBizType: 1, sender: '444555666', createdAt: t0, isMyMessage: true, parsedContent: { aweType: 700, text: '你好呀' } });
    const mSelf = mkMsg('7500000000000000002', { serverId: '7500000000000000002', conversationId: '0:1:111222333:444555666', conversationBizType: 1, sender: '111222333', createdAt: t1, isMyMessage: true, parsedContent: { aweType: 0, text: '我回你了' } });
    const mSys = mkMsg('7500000000000000003', { serverId: '7500000000000000003', conversationId: '0:1:111222333:444555666', conversationBizType: 1, sender: '111222333', createdAt: t1, isMyMessage: true, parsedContent: { aweType: 701, text: '撤回了一条消息' } });
    const mGrp = mkMsg('7500000000000000004', { serverId: '7500000000000000004', conversationId: '0:2:111222333:999888777', conversationBizType: 2, sender: '444555666', createdAt: t1, parsedContent: { aweType: 0, text: '群消息跳过' } });
    const r = await run('douyin', 'messages', '111222333', '111222333', doc(mPeer, mSelf, mSys, mGrp), loc('https://www.douyin.com/'));
    assert.equal(r.ok, true, JSON.stringify(r));
    const dm = r.data.records.filter(x => x.record === 'dm');
    assert.equal(dm.length, 2, '只采私聊普通消息，跳过撤回/系统行与群聊：' + JSON.stringify(dm));
    assert.equal(dm[0].conversation_id, '444555666', 'conversation_id 规范化为对端纯数字 UID');
    assert.equal(dm[0].sender_id, '444555666');
    assert.equal(dm[0].from_self, false, '即使 isMyMessage=true，仍以 sender===selfUid 判为对方来信');
    assert.equal(dm[0].ts_ms, 1798395000123);
    assert.equal(dm[0].text, '你好呀');
    assert.equal(dm[1].conversation_id, '444555666');
    assert.equal(dm[1].sender_id, '111222333');
    assert.equal(dm[1].from_self, true);
    assert.equal(dm[1].ts_ms, 1798395060456);
    n++;
  }

  // 12) 抖音图片/表情包无正文私信：按原生 aweType 给出类型提示（不含 URL/密钥/字节），仍按 sender===selfUid 判方向
  {
    const mkMsg = (serverId, message) => {
      const node = el('div', { 'data-message-server-id': serverId });
      node['__reactFiber$test'] = { return: { return: { return: { memoizedProps: { message } } } } };
      return node;
    };
    const t0 = new Date(1798395000123);
    const base = { conversationId: '0:1:111222333:444555666', conversationBizType: 1, sender: '444555666', createdAt: t0 };
    const mImg = mkMsg('7500000000000000011', { ...base, serverId: '7500000000000000011', parsedContent: { aweType: 2702, text: '', resource_url: { origin_url_list: ['https://example.invalid/cipher'], skey: '00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff' } } });
    const mStickerNoUrl = mkMsg('7500000000000000012', { ...base, serverId: '7500000000000000012', parsedContent: { aweType: 500, display_name: '[害羞]' } });
    const mImgNoKey = mkMsg('7500000000000000013', { ...base, serverId: '7500000000000000013', parsedContent: { aweType: 2704, resource_url: { origin_url_list: ['https://example.invalid/cipher'] } } });
    const mEmpty = mkMsg('7500000000000000014', { ...base, serverId: '7500000000000000014', parsedContent: { aweType: 700, text: '' } });
    const mWithText = mkMsg('7500000000000000015', { ...base, serverId: '7500000000000000015', parsedContent: { aweType: 700, text: '配图文字', richTextInfos: [] } });
    const r = await run('douyin', 'messages', '111222333', '111222333', doc(mImg, mStickerNoUrl, mImgNoKey, mEmpty, mWithText), loc('https://www.douyin.com/'));
    assert.equal(r.ok, true, JSON.stringify(r));
    const dm = r.data.records.filter(x => x.record === 'dm');
    assert.equal(dm.length, 4, '图片/表情包/缺密钥图片/有正文都采；空文本无类型不建：' + JSON.stringify(dm));
    assert.deepEqual(dm[0].attachments, [{ kind: 'image', status: 'metadata-only', reason: 'media-fetch-unavailable' }]);
    assert.equal(dm[0].text, '', '图片无正文且不拿 DOM 文本冒充');
    assert.equal(JSON.stringify(dm).includes('example.invalid'), false, '不回传 URL');
    assert.equal(JSON.stringify(dm).includes('001122334455'), false, '不回传密钥');
    assert.deepEqual(dm[1].attachments, [{ kind: 'sticker', status: 'metadata-only', reason: 'media-url-missing' }]);
    assert.deepEqual(dm[2].attachments, [{ kind: 'image', status: 'metadata-only', reason: 'media-url-or-key-missing' }]);
    assert.equal(dm[3].text, '配图文字');
    n++;
  }

  console.log(n, 'PASS offline inbound DOM checks');
})().catch(e => { console.error(e); process.exitCode = 1; });
