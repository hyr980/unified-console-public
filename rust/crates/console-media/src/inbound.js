// 固定只读入站采集脚本（嵌入 async 函数体；只读当前已打开的平台页面 DOM，不点击、不发送、不访问跨域地址）。
// 脚本标识：uc-inbound-collect-v1（与 inbound.rs 的 SCRIPT_ID 对应；测试桩和审计用它识别固定脚本）。
// 说明：真实站点 DOM 选择器为模板，未对真实 B 站 / 抖音页面验收；仅在隔离合成页面与离线 DOM 夹具中验证。
// 参数由 Rust 端白名单注入：platform='bili'|'douyin'，scope='messages'|'reviews'，account 为当前登录稳定账号，
// selfAccount 为群聊判断「@ 本账号」用的稳定 ID（可为 null，此时只认页面明确标记）。
// 返回的每条记录只含稳定 ID、时间、正文（仅供 Rust 内存触发词匹配，不回传/不落盘）与明确的 @ 标记。
const SCRIPT_ID = 'uc-inbound-collect-v1';
const fail = (code, why) => ({ ok: false, code, missing_reason: why || code, scriptId: SCRIPT_ID });
if (scope !== 'messages' && scope !== 'reviews') return fail('inbound-scope-unknown', '未知入站采集范围');
const host = location.hostname;
// Synthetic records enter via the separate feed, never via real page collection.
const bili = platform === 'bili';
// 消息/评论只在主站或私信域；审核回读只在创作中心域（scope 已由 Rust 端白名单化）。
const creatorHost = bili ? host === 'member.bilibili.com' : host === 'creator.douyin.com';
const msgHost = bili ? (host === 'www.bilibili.com' || host === 'message.bilibili.com') : host === 'www.douyin.com';
const allowed = scope === 'reviews' ? creatorHost : (scope === 'messages' ? msgHost : false);
if (!allowed) return fail(scope === 'reviews' ? 'review-page-required' : 'inbound-wrong-page-origin', scope === 'reviews' ? '请先在实例内打开创作中心稿件管理页' : '当前页面不是该平台的 https 已登录网页，拒绝采集');
if (location.origin !== 'https://' + host) return fail('inbound-wrong-page-origin', '当前页面不是该平台的 https 已登录网页，拒绝采集');
const records = [];
const LIMIT = 200;
const attr = (el, ...names) => {
  for (const n of names) { const v = el.getAttribute(n); if (v !== null && String(v).trim() !== '') return String(v).trim(); }
  return '';
};
const num = v => { const n = Number(v); return Number.isFinite(n) && n > 0 ? Math.round(n) : 0; };
const mentionsOf = el => Array.from(el.querySelectorAll('[data-mention-id]')).map(n => attr(n, 'data-mention-id')).filter(Boolean).slice(0, 8);
const done = scopeName => ({ ok: true, scriptId: SCRIPT_ID, data: { records: records.slice(0, LIMIT), source: 'page-dom', verification: 'unverified', scope: scopeName, containsPersonalProfile: false } });
const push = r => { if (records.length < LIMIT) records.push(r); };
const fiberProp = (el, propName, maxDepth = 8) => {
  if (!el) return null;
  const fk = Object.keys(el).find(k => k.startsWith('__reactFiber$'));
  if (!fk) return null;
  let cur = el[fk];
  for (let i = 0; cur && i < maxDepth; i++, cur = cur.return) {
    const mp = cur.memoizedProps;
    if (mp && typeof mp === 'object' && mp[propName] && typeof mp[propName] === 'object') return mp[propName];
  }
  return null;
};

// ── 真实 B 站页面结构适配（2026-12-28 在隔离 Chrome 的真实已登录页只读核对） ──
// 真实页面的时间只在本地化文本里（北京时间，UTC+8）：如「2026-12-28 02:50」「9分钟前」「9小时前」。解析不成返回 0，该条跳过——
// 不按到达时间猜，避免把旧消息当成新来信。合成模板里的 data-ts 是平台毫秒时间戳，不走这里。
const NOW_MS = Date.now();
const parseCnTime = raw => {
  const t = String(raw || '').trim();
  if (!t) return 0;
  if (t === '刚刚') return NOW_MS;
  let m = t.match(/^(\d+)\s*秒前$/); if (m) return NOW_MS - Number(m[1]) * 1000;
  m = t.match(/^(\d+)\s*分钟前$/); if (m) return NOW_MS - Number(m[1]) * 60000;
  m = t.match(/^(\d+)\s*小时前$/); if (m) return NOW_MS - Number(m[1]) * 3600000;
  const bj = (y, mo, d, h, mi) => Date.UTC(y, mo - 1, d, h - 8, mi);
  m = t.match(/^(\d{4})[年\-/](\d{1,2})[月\-/](\d{1,2})日?\s+(\d{1,2}):(\d{2})$/);
  if (m) return bj(+m[1], +m[2], +m[3], +m[4], +m[5]);
  const todayBj = new Date(NOW_MS + 8 * 3600000);
  m = t.match(/^(\d{1,2})[月\-/](\d{1,2})日?\s+(\d{1,2}):(\d{2})$/);
  if (m) return bj(todayBj.getUTCFullYear(), +m[1], +m[2], +m[3], +m[4]);
  m = t.match(/^昨天\s+(\d{1,2}):(\d{2})$/);
  if (m) { const y = new Date(NOW_MS + 8 * 3600000 - 86400000); return bj(y.getUTCFullYear(), y.getUTCMonth() + 1, y.getUTCDate(), +m[1], +m[2]); }
  return 0;
};

if (scope === 'messages') {
  const findDouyinSelfUid = () => {
    const direct = String(selfAccount || account || '').trim();
    if (/^\d{3,30}$/.test(direct)) return direct;
    try {
      const rd = typeof document.getElementById === 'function' ? document.getElementById('RENDER_DATA') : null;
      if (rd && rd.textContent) {
        const decoded = decodeURIComponent(rd.textContent);
        const m = decoded.match(/"(?:uid|user_id|userId)"\s*:\s*"?(\d{5,25})"?/);
        if (m) return m[1];
      }
    } catch (_) {}
    return '';
  };
  // 私信 / 群聊：只读当前页面已加载的会话面板里的消息节点（与受控发送模板同一批稳定目标属性）。
  const panelSel = bili
    ? '.chat-container[data-user-id],.chat-container[data-group-id],[data-chat-id][data-user-id],[data-chat-id][data-group-id]'
    : '[data-e2e="chat-panel"][data-user-id],[data-e2e="chat-panel"][data-group-id]';
  const panels = Array.from(document.querySelectorAll(panelSel));
  for (const panel of panels) {
    const group = attr(panel, 'data-group-id');
    const peer = attr(panel, 'data-user-id');
    const conv = group || peer;
    if (!conv) continue;
    for (const it of Array.from(panel.querySelectorAll('[data-msg-id]'))) {
      const mid = attr(it, 'data-msg-id');
      const sid = attr(it, 'data-sender-id');
      const ts = num(attr(it, 'data-ts'));
      if (!mid || !ts) continue;
      const markedSelf = attr(it, 'data-from-self') === '1';
      const fromSelf = markedSelf || (!!selfAccount && sid === selfAccount);
      const body = it.querySelector('.msg-text,[data-e2e="msg-text"]') || it;
      const text = String(body.textContent || '').trim().slice(0, 2000);
      if (group) {
        // 「@ 本账号」只认页面/平台明确给出的标记，且本账号自己发出的消息一律不算。
        const mark = attr(it, 'data-mentions-account') === '1' || (!!selfAccount && mentionsOf(it).includes(selfAccount));
        push({ record: 'group', group_id: group, message_id: mid, sender_id: sid, sender_name: '', text, ts_ms: ts, mentions_account: mark && !fromSelf, from_self: fromSelf, mentions: mentionsOf(it) });
      } else {
        const viaPhone = fromSelf && (attr(it, 'data-via-phone') === '1' || attr(it, 'data-client') === 'phone');
        push({ record: 'dm', conversation_id: conv, message_id: mid, sender_id: fromSelf && !sid ? (account || '') : sid, sender_name: '', text, ts_ms: ts, from_self: fromSelf, via_phone: viaPhone, mentions: mentionsOf(it) });
      }
    }
  }
  // 评论：只读当前作品页已加载的一级评论（不展开、不点击、不滚动）。
  // ⚠️ 真实站点安全护栏（Fail-Closed）：仅当能明确核实当前 /video/<id> 作品属于本账号时才采页面评论，
  // 绝不把刷到的别人视频评论区抓成入站值班通知！
  const work = bili ? (location.pathname.match(/^\/video\/(BV[0-9A-Za-z]{10})/) || [])[1] : (location.pathname.match(/^\/video\/(\d{8,})/) || [])[1];
  if (work) {
    const tplOwnerEl = document.querySelector('[data-work-author-id]');
    const tplOwnerId = tplOwnerEl ? attr(tplOwnerEl, 'data-work-author-id') : '';
    const tplSelfIds = new Set([String(account || '').trim(), String(selfAccount || '').trim()].filter(Boolean));
    const tplAllowed = !tplOwnerId || tplSelfIds.has(tplOwnerId);
    const commentSel = bili ? '[data-comment-id][data-author-id]' : '[data-e2e="comment-item"][data-comment-id][data-author-id]';
    if (tplAllowed) {
      for (const it of Array.from(document.querySelectorAll(commentSel))) {
        const cid = attr(it, 'data-comment-id');
        const aid = attr(it, 'data-author-id');
        const tsRaw = num(attr(it, 'data-ts')) || num(attr(it, 'data-ctime'));
        const ts = tsRaw > 0 && tsRaw < 100000000000 ? tsRaw * 1000 : tsRaw;
        if (!cid || !aid || !ts) continue;
        const body = it.querySelector('.comment-text,[data-e2e="comment-text"]') || it;
        push({ record: 'comment', work_id: work, comment_id: cid, author_id: aid, author_name: '', text: String(body.textContent || '').trim().slice(0, 2000), ts_ms: ts, mentions: mentionsOf(it) });
      }
    }
    // 真实 B 站作品页（2026-12-28 只读核对）：评论在 <bili-comments> 的多层开放 shadow root 里，
    // 路径 host.shadowRoot → bili-comment-thread-renderer.shadowRoot → bili-comment-renderer.shadowRoot；
    // 评论 ID = bili-comment-renderer[id]（base36 rpid），作者 = bili-comment-user-info.shadowRoot #user-name[data-user-profile-id]，
    // 时间 = bili-comment-action-buttons-renderer.shadowRoot #pubdate 的本地化文本（无原始时间戳属性）。
    // 仅当 __INITIAL_STATE__.videoData.owner.mid 与当前登录账号一致（自家作品）时才采集；非自家作品由 x/msgfeed/reply 覆盖回复通知。
    if (bili) {
      const st = typeof globalThis !== 'undefined' ? globalThis.__INITIAL_STATE__ : null;
      const ownerMid = String((st && st.videoData && st.videoData.owner && st.videoData.owner.mid) || '').trim();
      const selfBiliUid = String(selfAccount || account || '').trim();
      const ownBiliWork = /^\d{3,30}$/.test(selfBiliUid) && ownerMid === selfBiliUid;
      const host = ownBiliWork ? document.querySelector('bili-comments') : null;
      const sr = host && host.shadowRoot;
      if (sr) {
        for (const thr of Array.from(sr.querySelectorAll('bili-comment-thread-renderer')).slice(0, LIMIT)) {
          const tsr = thr.shadowRoot;
          const cr = tsr && tsr.querySelector('bili-comment-renderer');
          const rsr = cr && cr.shadowRoot;
          if (!rsr) continue;
          const cid = String(cr.getAttribute('id') || '').trim();
          const ui = rsr.querySelector('bili-comment-user-info');
          const nameEl = ui && ui.shadowRoot ? ui.shadowRoot.querySelector('#user-name') : null;
          const aid = nameEl ? String(nameEl.getAttribute('data-user-profile-id') || '').trim() : '';
          const actions = rsr.querySelector('bili-comment-action-buttons-renderer');
          const pd = actions && actions.shadowRoot ? actions.shadowRoot.querySelector('#pubdate') : null;
          const ts = parseCnTime(pd ? pd.textContent : '');
          if (!cid || !aid || !ts) continue;
          const rich = rsr.querySelector('bili-rich-text');
          const text = rich && rich.shadowRoot ? Array.from(rich.shadowRoot.querySelectorAll('p')).map(p => String(p.textContent || '')).join('\n').trim().slice(0, 2000) : '';
          // 真实页面不提供可信的「@ 本账号」标记（富文本链接不是稳定 ID），mentions 留空、不臆造。
          push({ record: 'comment', work_id: work, comment_id: cid, author_id: aid, author_name: '', text, ts_ms: ts, mentions: [] });
        }
      }
    } else {
      // 真实抖音作品页（/video/<19位id>）：仅当明确核实该作品作者为当前登录账号时才采评论区，
      // 避免把浏览别人视频加载出的公开评论区误当成自家作品评论通知。
      const selfUidDy = findDouyinSelfUid();
      const selfDyIds = new Set([String(account || '').trim(), String(selfAccount || '').trim(), selfUidDy].filter(Boolean));
      const dyCommentItems = Array.from(document.querySelectorAll('[data-e2e="comment-item"]')).slice(0, LIMIT);
      const collectDyWorkAuthorIds = () => {
        const ids = [];
        const addId = (v) => { const s = String(v || '').trim(); if (s && !ids.includes(s)) ids.push(s); };
        for (const box of Array.from(document.querySelectorAll('[data-e2e="video-detail"],[data-e2e="detail-video-info"]'))) {
          addId(attr(box, 'data-author-id', 'data-sec-uid'));
          for (const a of Array.from(box.querySelectorAll('a'))) {
            const href = attr(a, 'href');
            const m = href.match(/\/user\/(MS4w[\w-]{8,180})/);
            if (m) addId(m[1]);
          }
          for (const key of ['awemeInfo', 'videoDetail', 'detail', 'aweme']) {
            const info = fiberProp(box, key, 10);
            const au = info && (info.authorInfo || info.author);
            if (au) { addId(au.secUid); addId(au.sec_uid); addId(au.uid); }
          }
        }
        if (dyCommentItems.length) {
          for (const key of ['awemeInfo', 'videoDetail', 'detail', 'aweme']) {
            const info = fiberProp(dyCommentItems[0], key, 12);
            const au = info && (info.authorInfo || info.author);
            if (au) { addId(au.secUid); addId(au.sec_uid); addId(au.uid); }
          }
        }
        try {
          const rd = typeof document.getElementById === 'function' ? document.getElementById('RENDER_DATA') : null;
          if (rd && rd.textContent) {
            const obj = JSON.parse(decodeURIComponent(rd.textContent));
            const stack = [obj];
            let steps = 0;
            while (stack.length && steps < 400) {
              steps++;
              const cur = stack.pop();
              if (!cur || typeof cur !== 'object') continue;
              if (String(cur.awemeId || cur.aweme_id || '') === work) {
                const au = cur.authorInfo || cur.author;
                if (au && typeof au === 'object') { addId(au.secUid); addId(au.sec_uid); addId(au.uid); }
              }
              for (const val of Object.values(cur)) {
                if (val && typeof val === 'object') stack.push(val);
              }
            }
          }
        } catch (_) {}
        return ids;
      };
      const dyWorkAuthors = dyCommentItems.length ? collectDyWorkAuthorIds() : [];
      const ownDouyinWork = dyWorkAuthors.length > 0 && dyWorkAuthors.some(id => selfDyIds.has(id));
      if (ownDouyinWork) {
        for (const it of dyCommentItems) {
          if (attr(it, 'data-comment-id') && attr(it, 'data-author-id')) continue; // 已由模板路径处理
          const ci = fiberProp(it, 'commentInfo', 6);
          if (!ci || String(ci.replyId ?? '0') !== '0') continue;
          const cid = String(ci.cid || '').trim();
          const aid = String((ci.user && ci.user.uid) || '').trim();
          const tsRaw = num(ci.createTime);
          const ts = tsRaw > 0 && tsRaw < 100000000000 ? tsRaw * 1000 : tsRaw;
          if (!/^\d{3,30}$/.test(cid) || !/^\d{3,30}$/.test(aid) || !ts) continue;
          const text = String(ci.text || '').trim().slice(0, 2000);
          push({ record: 'comment', work_id: work, comment_id: cid, author_id: aid, author_name: '', text, ts_ms: ts, mentions: [] });
        }
      }
    }
  }
  // 真实 B 站私信页（message.bilibili.com，2026-12-28 只读核对）：只读「当前已打开的这一个会话」已加载的消息。
  // 结构：会话列表 [class*="_SessionList_"] > [data-id="contact_<uid>"]，激活项 class 含 SessionItemIsActive；
  // 聊天窗 [class*="_ChatContent_"] > [class*="_MessageList_"] 的行：时间分隔行 class 含 _Msg__Time_（本地化文本，
  // 「YYYY年MM月DD日 HH:mm」「9分钟前」「9小时前」等）；消息行 [data-msg-key]（19 位十进制稳定键），
  // 自己发的行 class 含 _MsgIsMe_，正文在 [class*="_MsgText_"]。真实页面没有 data-ts / data-sender-id / data-from-self。
  // 只处理前缀 contact（私信）；其他会话类型（群聊等）在真实页面拿不到稳定群 ID 与「@ 本账号」标记，不在这里猜，跳过。
  // 手机端来源无法从真实页面判定：via_phone 恒为 false（不臆造），由合成源覆盖手机已回场景。
  if (bili) {
    const hasCls = (e, part) => String(e.className || '').includes(part);
    const active = Array.from(document.querySelectorAll('[data-id]')).find(x => hasCls(x, 'SessionItem') && hasCls(x, 'SessionItemIsActive'));
    const convId = active ? String(active.getAttribute('data-id') || '').trim() : '';
    const cc = Array.from(document.querySelectorAll('div')).find(x => hasCls(x, '_ChatContent_'));
    const listEl = cc ? Array.from(cc.querySelectorAll('div')).find(x => hasCls(x, '_MessageList_')) : null;
    // 会话 D: 真实 data-id 形如 `contact_<uid>`（对端纯数字 UID）。UC 的 DM 语义要求 conversation_id 与对方 sender_id 一致
    // （assigned.rs 会按 t.conversation_id != t.sender_id 拒为 unverified-conversation），所以只取 `contact_` 后的纯数字 UID 作为 conversation_id；
    // 非 contact_ 前缀或后缀不是纯数字的，一律跳过不猜（不把昵称/头像地址当 ID）。
    const peerUid = convId.startsWith('contact_') ? convId.slice('contact_'.length) : '';
    if (/^\d+$/.test(peerUid) && peerUid.length >= 3 && peerUid.length <= 30 && listEl) {
      let lastTs = 0;
      for (const row of Array.from(listEl.children)) {
        // 时间分隔与消息可在同一行：真实页面里带 [data-msg-key] 的 _Msg_ 行内，部分行还含 _Msg__Time_ 文本（本地化时间）。
        const tEl = Array.from(row.querySelectorAll('div')).find(x => hasCls(x, '_Msg__Time_'));
        if (tEl) lastTs = parseCnTime(tEl.textContent);
        const node = row.querySelector('[data-msg-key]');
        if (!node || !lastTs) continue;
        const cls = String(row.className || '');
        const mid = String(node.getAttribute('data-msg-key') || '').trim();
        const fromSelf = /_MsgIsMe_/.test(cls);
        const body = Array.from(node.querySelectorAll('div')).find(x => hasCls(x, '_MsgText_')) || node;
        const text = String(body.textContent || '').trim().slice(0, 2000);
        const sender = fromSelf ? (account || '') : peerUid;
        push({ record: 'dm', conversation_id: peerUid, message_id: mid, sender_id: sender, sender_name: '', text, ts_ms: lastTs, from_self: fromSelf, via_phone: false, mentions: [] });
      }
    }
  } else {
    // 真实抖音私信（双路只读）：
    //   1) 页面初始化时注入的官方 Frontier WebSocket 只读旁听缓冲（Symbol.for('__ucDyWsTap')），刷视频/在首页时也能收到私信；
    //   2) 已打开聊天窗（#imSaasContainerId）的 [data-message-server-id] __reactFiber$ 上游 memoizedProps.message。
    // 方向严禁信 isMyMessage（实测恒 true），只认 String(sender) === selfUid；conversation_id 规范化为对端纯数字 peerUid。
    const selfUid = findDouyinSelfUid();
    // 媒体类型提示（仅类型/原因，不含 URL/密钥/字节）：与 outbound.js 同一套原生 aweType 映射。
    const dyMediaOf = (pc) => {
      if (!pc || typeof pc !== 'object') return [];
      const awe = Number(pc.aweType);
      if (awe === 701) return [];
      if ([2702, 2703, 2704].includes(awe)) {
        const hasUrl = !!(pc.resource_url && ((Array.isArray(pc.resource_url.origin_url_list) && pc.resource_url.origin_url_list.length) || (Array.isArray(pc.resource_url.large_url_list) && pc.resource_url.large_url_list.length) || (Array.isArray(pc.resource_url.medium_url_list) && pc.resource_url.medium_url_list.length)));
        const hasKey = !!(pc.resource_url && typeof pc.resource_url.skey === 'string' && pc.resource_url.skey.length >= 32);
        const reason = !hasUrl || !hasKey ? 'media-url-or-key-missing' : 'media-fetch-unavailable';
        return [{ kind: 'image', status: 'metadata-only', reason }];
      }
      if ([500, 501, 507, 508, 510, 514, 516].includes(awe)) {
        const hasUrl = !!(pc.url && Array.isArray(pc.url.url_list) && pc.url.url_list.length);
        return [{ kind: 'sticker', status: 'metadata-only', reason: hasUrl ? 'media-fetch-unavailable' : 'media-url-missing' }];
      }
      if (pc.resource_url && pc.duration) return [{ kind: 'voice', status: 'metadata-only', reason: 'media-fetch-unavailable' }];
      if (pc.video && pc.video.vid && pc.poster && ((pc.poster.origin_url_list || []).length || (pc.poster.url_list || []).length)) return [{ kind: 'video-cover', status: 'metadata-only', reason: 'media-fetch-unavailable' }];
      return [];
    };
    const seenDy = new Set();
    const pushDy = (rec) => {
      if (!rec || !rec.message_id || seenDy.has(rec.message_id)) return;
      seenDy.add(rec.message_id);
      push(rec);
    };
    // 路 1：读取官方 Frontier WebSocket 只读旁听队列（不发包、不改帧、刷视频时也可收私信）
    // 严格要求已拿到本账号纯数字 selfUid 且会话包含 selfUid，绝不在 selfUid 未知时盲猜方向（from_self）。
    if (/^\d{3,30}$/.test(selfUid)) {
      try {
        const tap = window[Symbol.for('__ucDyWsTap')];
        if (tap && Array.isArray(tap.records)) {
          for (const r of tap.records.slice(-LIMIT)) {
            if (!r || !r.message_id || !r.sender_id) continue;
            const u1 = String(r._u1 || '');
            const u2 = String(r._u2 || '');
            if (!u1 || !u2 || (u1 !== selfUid && u2 !== selfUid)) continue;
            const conv = u1 === selfUid ? u2 : u1;
            const fromSelf = String(r.sender_id) === selfUid;
            const ts = Math.trunc(num(r.ts_ms));
            if (!/^\d{3,30}$/.test(conv) || !/^\d{3,30}$/.test(String(r.message_id)) || !/^\d{3,30}$/.test(String(r.sender_id)) || !ts) continue;
            // 转发的 JSON 字段（raw）里的媒体类型提示；旧字段只用 text。
            const raws = Array.isArray(r.attachment_hints) ? r.attachment_hints : [];
            pushDy({ record: 'dm', conversation_id: conv, message_id: String(r.message_id), sender_id: String(r.sender_id), sender_name: '', text: String(r.text || '').trim().slice(0, 2000), ts_ms: ts, from_self: fromSelf, via_phone: false, mentions: [], attachments: raws.slice(0, 8) });
          }
        }
      } catch (_) {}
    }
    // 路 2：已打开聊天窗 DOM Fiber（补充历史/刚切换会话的消息）
    if (/^\d{3,30}$/.test(selfUid)) {
      for (const node of Array.from(document.querySelectorAll('[data-message-server-id]')).slice(0, LIMIT)) {
        const msg = fiberProp(node, 'message', 8);
        if (!msg || Number(msg.conversationBizType) !== 1) continue;
        // 真实抖音网页版私信中 aweType=700 即为普通文本私信，仅跳过 701（撤回/系统行）
        const awe = msg.parsedContent && msg.parsedContent.aweType;
        if (Number(awe) === 701) continue;
        const mid = String(msg.serverId || attr(node, 'data-message-server-id') || '').trim();
        const sender = String(msg.sender || '').trim();
        const parts = String(msg.conversationId || '').split(':');
        if (parts.length !== 4 || !/^\d{3,30}$/.test(mid) || !/^\d{3,30}$/.test(sender)) continue;
        const u1 = parts[2], u2 = parts[3];
        if (!/^\d{3,30}$/.test(u1) || !/^\d{3,30}$/.test(u2) || u1 === u2) continue;
        let peerUid = '';
        if (u1 === selfUid) peerUid = u2;
        else if (u2 === selfUid) peerUid = u1;
        else continue;
        const fromSelf = sender === selfUid;
        if (!fromSelf && sender !== peerUid) continue;
        const ts = msg.createdAt instanceof Date ? msg.createdAt.getTime() : num(msg.createdAt);
        if (!ts) continue;
        const rawText = (msg.parsedContent && typeof msg.parsedContent.text === 'string') ? msg.parsedContent.text : String(node.textContent || '');
        const hints = dyMediaOf(msg.parsedContent);
        if (!rawText.trim() && hints.length === 0) continue;
        pushDy({ record: 'dm', conversation_id: peerUid, message_id: mid, sender_id: sender, sender_name: '', text: rawText.trim().slice(0, 2000), ts_ms: ts, from_self: fromSelf, via_phone: false, mentions: [], attachments: hints });
      }
    }
  }
  // ── B 站全局只读 Web 接口采集（无需切到私信页，首页/视频页均可全局发现新私信与新评论回复） ──
  if (bili && typeof fetch === 'function' && !['127.0.0.1', 'localhost'].includes(host)) {
    // B 站接口会返回 19 位 int64 ID（如 msg_key / source_id / id），直接 res.json() 会丢 IEEE-754 double 精度（末尾变 000）。
    // 先跳过字符串字面量，仅把 >=16 位的裸整数字面量包成字符串再 JSON.parse。
    const parseJsonBigIds = (raw) => JSON.parse(String(raw || '').replace(/"(?:\\.|[^"\\])*"|(-?\d{16,})(?=\s*[,}\]])/g, (m, num) => (num ? `"${num}"` : m)));
    const selfUid = String(selfAccount || account || '').trim();
    const seenIds = new Set(records.map(r => r.message_id || r.comment_id).filter(Boolean));
    const RECENT_MS = 15 * 60 * 1000;
    try {
      const sr = await fetch('https://api.vc.bilibili.com/session_svr/v1/session_svr/get_sessions?session_type=1&group_fold=0&unfollow_fold=0&sort_rule=2&size=20&build=0&mobi_app=web', { credentials: 'include' });
      if (sr.ok) {
        const sj = parseJsonBigIds(await sr.text());
        const list = sj && sj.code === 0 && sj.data && Array.isArray(sj.data.session_list) ? sj.data.session_list : [];
        for (const s of list.slice(0, 20)) {
          const talker = String(s.talker_id || '').trim();
          const lm = s.last_msg;
          if (!/^\d{3,30}$/.test(talker) || !lm) continue;
          const mid = String(lm.msg_key || '').trim();
          const sender = String(lm.sender_uid || '').trim();
          const tsSec = Number(lm.timestamp || 0);
          const ts = tsSec > 0 ? Math.trunc(tsSec < 1e12 ? tsSec * 1000 : tsSec) : 0;
          if (!mid || !/^\d{3,30}$/.test(sender) || !ts || seenIds.has(mid)) continue;
          const fromSelf = !!selfUid && sender === selfUid;
          const unread = Number(s.unread_count || 0);
          // 仅采集有未读标记或 15 分钟内的新消息，避免首次开启把陈年旧私信全部重推唤醒
          if (unread <= 0 && (NOW_MS - ts > RECENT_MS)) continue;
          let text = '';
          try {
            const parsed = JSON.parse(String(lm.content || '{}'));
            text = String(parsed.content || parsed.text || parsed.title || '').trim();
          } catch (_) {
            text = String(lm.content || '').trim();
          }
          seenIds.add(mid);
          push({ record: 'dm', conversation_id: talker, message_id: mid, sender_id: sender, sender_name: '', text: text.slice(0, 2000), ts_ms: ts, from_self: fromSelf, via_phone: false, mentions: [] });
        }
      }
    } catch (_) {}
    try {
      const rr = await fetch('https://api.bilibili.com/x/msgfeed/reply?build=0&mobi_app=web', { credentials: 'include' });
      if (rr.ok) {
        const rj = parseJsonBigIds(await rr.text());
        const items = rj && rj.code === 0 && rj.data && Array.isArray(rj.data.items) ? rj.data.items : [];
        for (const it of items.slice(0, 20)) {
          const cid = String((it.item && it.item.source_id) || it.id || '').trim();
          const aid = String((it.user && it.user.mid) || '').trim();
          const tsSec = Number(it.reply_time || 0);
          const ts = tsSec > 0 ? Math.trunc(tsSec < 1e12 ? tsSec * 1000 : tsSec) : 0;
          if (!cid || !/^\d{3,30}$/.test(aid) || !ts || seenIds.has(cid)) continue;
          if (selfUid && aid === selfUid) continue;
          if (NOW_MS - ts > RECENT_MS) continue;
          const uri = String((it.item && it.item.uri) || '');
          const bvid = (uri.match(/(BV[0-9A-Za-z]{10})/) || [])[1] || String((it.item && it.item.subject_id) || '').trim();
          if (!bvid) continue;
          const text = String((it.item && it.item.source_content) || '').trim().slice(0, 2000);
          seenIds.add(cid);
          push({ record: 'comment', work_id: bvid, comment_id: cid, author_id: aid, author_name: '', text, ts_ms: ts, mentions: [] });
        }
      }
    } catch (_) {}
  }
  return done('messages');
}

if (scope === 'reviews') {
  // 投稿审核回读：只读创作中心当前页已列出的稿件行；不改页面、不点任何按钮。
  const creatorHost = bili ? host === 'member.bilibili.com' : host === 'creator.douyin.com';
  if (!creatorHost) return fail('review-page-required', '请先在实例内打开创作中心稿件管理页');
  const rows = Array.from(document.querySelectorAll('[data-task-id][data-review-status]'));
  const labels = new Map([['已提交','submitted'],['审核中','reviewing'],['审核通过','approved'],['已发布','approved'],['已通过','approved'],['已退回','returned'],['退回修改','returned'],['审核不通过','rejected'],['未通过','rejected'],['已拒绝','rejected']]);
  const selector=bili?'[data-bvid],.article-card,.archive-item':'[data-item-id],[data-e2e="creator-video-item"],[data-aweme-id]';
  const perId=new Map();
  for(const row of document.querySelectorAll(selector)){
    if(row.hasAttribute('data-task-id'))continue;
    const href=row.querySelector('a[href*="/video/"]')?.getAttribute('href');
    let pathId='';
    if(href){
      try {
        const url=new URL(href,location.origin);
        if(url.origin!==(bili?'https://www.bilibili.com':'https://www.douyin.com'))continue;
        pathId=url.pathname.match(/^\/video\/([^/]+)\/?$/)?.[1] || '';
      }catch{continue}
    }
    const key=(bili?attr(row,'data-bvid'):attr(row,'data-item-id','data-aweme-id')) || pathId;
    if(!(bili?/^BV[A-Za-z0-9]{10}$/:/^\d{15,22}$/).test(key) || (pathId && pathId!==key))continue;
    const title=String(row.querySelector('[data-field="title"],.title,[data-e2e="video-title"]')?.textContent||'').trim();
    const label=String(row.querySelector('[data-field="status"],.status,[data-e2e="video-status"]')?.textContent||'').trim();
    const status=labels.get(label);
    if(!title || !label)continue;
    if(perId.has(key) || !status || title.length>200){perId.set(key,null);continue}
    const reason=String(row.querySelector('[data-field="reason"],.reject-reason')?.textContent||'').trim().slice(0,500);
    perId.set(key,{record:'review',task_id:key,title,status,reason:reason||null,platform_url:null,published_at:null,ts_ms:Date.now()});
  }
  for(const record of perId.values())if(record)push(record);
  for (const row of rows) {
    const task = attr(row, 'data-task-id');
    const status = attr(row, 'data-review-status');
    const ts = num(attr(row, 'data-observed-ms')) || Date.now();
    const titleEl = row.querySelector('[data-field="title"]');
    const reasonEl = row.querySelector('[data-field="reason"]');
    const url = attr(row, 'data-platform-url');
    const pub = num(attr(row, 'data-published-at'));
    if (!task || !status) continue;
    push({ record: 'review', task_id: task, title: titleEl ? String(titleEl.textContent || '').trim().slice(0, 200) : '', status, reason: reasonEl ? String(reasonEl.textContent || '').trim().slice(0, 500) : null, platform_url: url || null, published_at: pub || null, ts_ms: ts });
  }
  return { ok: true, scriptId: SCRIPT_ID, data: { records: records.slice(0, LIMIT), source: 'page-dom', verification: 'unverified', scope: 'reviews', containsPersonalProfile: false } };
}

return fail('inbound-scope-unknown', '未知入站采集范围');
