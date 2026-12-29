// Embedded in a fixed async function. Never evaluate text supplied by a member.
const fail = (code, reason) => ({ok:false, code, missing_reason:reason || code});
const dispatched = () => ({ok:true,data:{action:op,source:'page-dom',unverified:true,receipt:'unknown',retry:false}});
const bili = p === 'bili';
const creator = op === 'creation_submit';
const social = ['follow','unfollow','remove_follower','block_user'].includes(op);
const chat = ['dm_read','dm_reply','dm_send','group_send','interact_share'].includes(op);
const origin = bili ? (creator ? 'member' : chat ? 'message' : social ? 'space' : 'www')+'.bilibili.com'
                    : (creator ? 'creator' : 'www')+'.douyin.com';
if (location.origin !== 'https://'+origin) return fail('wrong-page-origin');
const visible = el => el && el.isConnected && el.getClientRects().length && !el.closest('[hidden],[aria-hidden="true"]') && getComputedStyle(el).visibility !== 'hidden';
function one(root, selector) {
  const found = Array.from(root.querySelectorAll(selector)).filter(visible);
  return found.length===1 ? found[0] : null;
}
function click(el) {
  if (!visible(el) || el.disabled || el.getAttribute('aria-disabled')==='true' || String(el.className?.baseVal ?? el.className ?? '').includes('_IsDisabled_')) return fail('control-unavailable');
  if (typeof el.click === 'function') el.click();
  else el.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, view: window }));
  return dispatched();
}
if(social){
  const profilePath = bili ? '/'+a.targetId : '/user/'+a.targetId;
  const current = () => location.pathname.replace(/\/$/,'')===profilePath;
  if(!current())return fail('profile-target-mismatch');
  const profile=one(document,'[data-profile-id="'+a.targetId+'"],[data-e2e="user-info"][data-user-id="'+a.targetId+'"],.h-inner[data-mid="'+a.targetId+'"]');
  if(!profile)return fail('profile-target-mismatch');
  const labels={follow:['关注','+ 关注','+关注'],unfollow:['取消关注'],block_user:['拉黑','加入黑名单'],remove_follower:['移除粉丝']};
  const controls=[...profile.querySelectorAll('button,[role="button"],.h-f-btn')].filter(b=>visible(b)&&labels[op].includes(b.textContent.trim()));
  if(controls.length!==1)return fail('profile-state-unconfirmed');
  const clicked=click(controls[0]);
  if(!clicked.ok||op==='follow')return clicked;
  await new Promise(r=>setTimeout(r,250));
  if(!current())return fail('profile-changed-after-click');
  const confirm=one(document,'[role="dialog"][data-target-id="'+a.targetId+'"][data-action="'+op+'"]');
  if(confirm){
    const yes=one(confirm,'[data-confirm],button.primary');
    if(!yes || !['确认','确定',...labels[op]].includes(yes.textContent.trim()))return fail('profile-result-unknown');
    return click(yes);
  }
  return clicked;
}
const video = a.bvid || a.itemId;
const sameVideo = () => location.pathname.split('/')[1]==='video' && location.pathname.split('/')[2]===video;
if (!chat && !creator && !sameVideo()) return fail('wrong-work');
if (creator) {
  const title=one(document,'input[placeholder*="标题"],input[data-e2e="upload-title"],[contenteditable="true"][data-placeholder*="标题"]');
  if (!title || (title.value ?? title.textContent).trim()!==a.title) return fail('creation-title-mismatch');
  const form=title.closest('form,.upload-container,.upload-content,[data-e2e="upload-form"]');
  if (!form || !one(form,'[data-upload-status="success"],.upload-success,[data-e2e="upload-success"]')) return fail('upload-not-ready');
  const submit=one(form,'button[type="submit"],.submit-add,[data-e2e="publish-button"]');
  if(!submit || !['投稿','立即投稿','发布','立即发布'].includes(submit.textContent.trim())) return fail('publish-button-unconfirmed');
  return click(submit);
}
if(op==='interact_coin'){
  const open=one(document,'.video-coin,[data-e2e="coin-button"]');
  if(!open || open.classList.contains('on') || open.getAttribute('aria-pressed')==='true')return fail('coin-unavailable');
  open.click();
  await new Promise(r=>setTimeout(r,350));
  const dialog=one(document,'.coin-dialog,.coin-operated,[data-e2e="coin-dialog"]');
  if(!dialog || !sameVideo())return fail('coin-dialog-unconfirmed');
  const amount=one(dialog,'[data-amount="'+a.amount+'"],.mc-box.'+(a.amount===1?'small':'big'));
  if(!amount)return fail('coin-amount-unavailable');
  amount.click();
  await new Promise(r=>setTimeout(r,80));
  if(!sameVideo() || !amount.matches('.active,.on,[aria-checked="true"]') ||
     dialog.querySelector('input:checked,[aria-checked="true"]:not([data-amount]),.like-checkbox.checked'))return fail('coin-options-unconfirmed');
  const confirm=one(dialog,'.coin-btn,button[type="submit"],[data-e2e="confirm-coin"]');
  if(!confirm||!/^确定|^确认投币/.test(confirm.textContent.trim()))return fail('coin-confirm-unavailable');
  return click(confirm);
}
const hasCls = (el, part) => !!el && String(el.className || '').includes(part);
function biliRealDmScope() {
  if (!bili || a.targetType !== 'dm' || !/^\d{3,30}$/.test(String(a.targetId || ''))) return null;
  const actives = Array.from(document.querySelectorAll('[data-id]')).filter(x => visible(x) && hasCls(x, 'SessionItem') && hasCls(x, 'SessionItemIsActive'));
  if (actives.length !== 1 || actives[0].getAttribute('data-id') !== 'contact_' + a.targetId) return null;
  const cc = one(document, '[class*="_ChatContent_"]');
  if (!cc) return null;
  if (cc.querySelector('[class*="_ChatFooter_"]')) return cc;
  const pEl = cc.parentElement;
  if (pEl && visible(pEl) && pEl.querySelector('[class*="_MessageList_"]') && pEl.querySelector('[class*="_ChatFooter_"]')) return pEl;
  return null;
}
const isRealBiliDm = sc => !!sc && bili && a.targetType === 'dm' && !sc.matches('[data-chat-id],[data-user-id],[data-e2e="chat-panel"]');
let dyPeerReason = '';
function douyinPeer(sc) {
  dyPeerReason = '';
  if (bili || a.targetType!=='dm' || !sc) { dyPeerReason = 'no-scope'; return null; }
  const targetIsNum = /^\d{3,30}$/.test(String(a.targetId || ''));
  const accIsNum = /^\d{3,30}$/.test(String(a.account || ''));
  const rows=[...sc.querySelectorAll('[data-message-server-id]')].filter(visible);
  if(!rows.length) { dyPeerReason = `im-rows=0 allRows=${sc.querySelectorAll('[data-message-server-id]').length}`; return null; }
  let hitNode = null, hitMsg = null, hitId = -1n;
  for(let r=0;r<rows.length;r++){
    const n=rows[r];
    let f=n[Object.keys(n).find(k=>k.startsWith('__reactFiber$'))], m;
    for(let i=0;f&&i<8;i++,f=f.return)if(f.memoizedProps?.message){m=f.memoizedProps.message;break}
    if(!m)continue;
    if(Number(m.conversationBizType)!==1)continue;
    // 真实抖音网页版私信中 aweType=700 即为普通文本私信，不可过滤；仅跳过 701（撤回/系统行）
    if(Number(m.parsedContent?.aweType)===701)continue;
    const sid = String(m.serverId || '');
    if(!/^\d{3,30}$/.test(sid))continue;
    const bid = BigInt(sid);
    if(bid > hitId){ hitId = bid; hitNode = n; hitMsg = m; }
  }
  if(!hitNode || !hitMsg) { dyPeerReason = `no-valid-biz1-msg rows=${rows.length}`; return null; }
  const node=hitNode, msg=hitMsg;
  const ids=String(msg.conversationId).split(':');
  if(ids.length!==4) { dyPeerReason = `bad-conv=${String(msg.conversationId)}`; return null; }
  if(targetIsNum && accIsNum){
    if(a.account===a.targetId || !ids.slice(2).includes(a.account) || !ids.slice(2).includes(a.targetId)) {
      dyPeerReason = `pair-mismatch u=${ids.slice(2).join(',')} t=${a.targetId}`;
      return null;
    }
    if(![a.account,a.targetId].includes(String(msg.sender))) {
      dyPeerReason = `sender-mismatch s=${String(msg.sender)}`;
      return null;
    }
  } else if(targetIsNum){
    if(!ids.slice(2).includes(a.targetId)) {
      dyPeerReason = `target-mismatch u=${ids.slice(2).join(',')} t=${a.targetId}`;
      return null;
    }
  } else {
    dyPeerReason = 'target-not-num';
    return null;
  }
  if(String(msg.serverId)!==node.getAttribute('data-message-server-id')) {
    dyPeerReason = `serverid-mismatch`;
    return null;
  }
  return {node,msg};
}
let scope;
let targetReason = '';
function target() {
  targetReason = '';
  if(chat){
    const attr=a.targetType==='group'?'data-group-id':'data-user-id';
    const tpl=one(document, '[data-chat-id]['+attr+'="'+a.targetId+'"],.chat-container['+attr+'="'+a.targetId+'"],[data-e2e="chat-panel"]['+attr+'="'+a.targetId+'"]');
    if(tpl || bili)return tpl || biliRealDmScope();
    const im=one(document,'#imSaasContainerId');
    if(!im) {
      const allIm = document.querySelectorAll('#imSaasContainerId').length;
      const globalRows = document.querySelectorAll('[data-message-server-id]').length;
      targetReason = `no-imSaas allIm=${allIm} globalRows=${globalRows}`;
      return null;
    }
    if(douyinPeer(im))return im;
    // 抖音非纯数字抖音号（如 a3490476272）或新会话首条私信：已通过后端本人/白名单门禁且当前已打开 Slate 输入框
    if(op==='dm_send' && !/^\d{3,30}$/.test(String(a.targetId||'')) && one(im,'[data-slate-editor="true"]'))return im;
    targetReason = dyPeerReason || 'douyin-peer-null';
    return null;
  }
  if(!sameVideo())return null;
  if(op==='comment_reply')return one(document,'[data-rpid="'+a.rootId+'"],[data-comment-id="'+a.rootId+'"]');
  return one(document,'.reply-box:not(.reply-item .reply-box),[data-e2e="comment-input-box"],.comment-send')
    || (!bili ? one(document,'[data-e2e="comment-input"],.comment-input-inner-container') : null);
}
if (!bili && op === 'dm_read' && a.lastMessageId) {
  try {
    const tap = window[Symbol.for('__ucDyWsTap')];
    if (tap && Array.isArray(tap.records)) {
      const hit = tap.records.find(r => r && String(r.message_id) === a.lastMessageId && String(r.sender_id) === a.targetId && (String(r.conversation_id) === a.targetId || [String(r._u1||''), String(r._u2||'')].includes(a.targetId)));
      if (hit && typeof hit.text === 'string' && hit.text.trim()) {
        return {ok:true,data:{text:hit.text.slice(0,4000),messageId:a.lastMessageId,taskId:a.taskId,source:'external'}};
      }
      if (hit && Array.isArray(hit.attachment_hints) && hit.attachment_hints.length) {
        // 无正文的图片/表情包：只回类型提示与原因，不含 URL/密钥/字节。
        return {ok:true,data:{text:'',messageId:a.lastMessageId,taskId:a.taskId,source:'external',attachments:hit.attachment_hints.slice(0,8)}};
      }
    }
  } catch (_) {}
}
scope=target();
if(!scope)return fail('target-not-confirmed', targetReason || 'target-not-confirmed');
let lastMsgReason = '';
function lastMessage(){
  lastMsgReason = '';
  if(!bili && scope.id==='imSaasContainerId') {
    const hit=douyinPeer(scope);
    if(!hit) { lastMsgReason = 'douyin-peer-missing'; return null; }
    if(String(hit.msg.sender)!==a.targetId || String(hit.msg.serverId)!==a.lastMessageId) {
      const allRows=[...scope.querySelectorAll('[data-message-server-id]')].filter(visible);
      const top = allRows.map(n=>{
        let f=n[Object.keys(n).find(k=>k.startsWith('__reactFiber$'))], m;
        for(let i=0;f&&i<8;i++,f=f.return)if(f.memoizedProps?.message){m=f.memoizedProps.message;break}
        return `${n.getAttribute('data-message-server-id')}(b=${m?.conversationBizType},a=${m?.parsedContent?.aweType},s=${m?.sender})`;
      }).slice(0,5).join('|');
      const hasExp = allRows.some(n=>n.getAttribute('data-message-server-id')===a.lastMessageId);
      lastMsgReason = `douyin-mismatch sender=${String(hit.msg.sender)} serverId=${String(hit.msg.serverId)} expected=${a.lastMessageId} rows=${allRows.length} hasExp=${hasExp} top=[${top}]`;
      return null;
    }
    return hit.node;
  }
  const tplMsgs=[...scope.querySelectorAll('[data-msg-id]')];
  if (tplMsgs.length || !isRealBiliDm(scope)) {
    if(scope.getAttribute('data-account-id') && scope.getAttribute('data-account-id')!==a.account)return null;
    const last=tplMsgs.at(-1);
    if(!last || last.getAttribute('data-msg-id')!==a.lastMessageId ||
       last.getAttribute('data-sender-id')!==a.targetId ||
       last.getAttribute('data-from-self')==='1' || last.getAttribute('data-via-phone')==='1')return null;
    return last;
  }
  const lists=Array.from(scope.querySelectorAll('[class*="_MessageList_"]')).filter(visible);
  if(lists.length!==1) { lastMsgReason = `bili-list-count=${lists.length}`; return null; }
  const list=lists[0];
  const nodes=[...list.querySelectorAll('[data-msg-key]')];
  if(!nodes.length) { lastMsgReason = 'bili-nodes=0'; return null; }
  const firstKey=nodes[0].getAttribute('data-msg-key')||'';
  const tailKey=nodes.at(-1).getAttribute('data-msg-key')||'';
  // B 站真实私信页 _MessageList_ 为倒序（最新消息在 idx=0，flex-direction: column-reverse）；
  // 用 BigInt 比较首尾 19 位 msg_key，兼容真实倒序页面与正序离线夹具。
  const isNewestFirst = nodes.length >= 2 && (
    getComputedStyle(list).flexDirection === 'column-reverse' ||
    (/^\d+$/.test(firstKey) && /^\d+$/.test(tailKey) && BigInt(firstKey) > BigInt(tailKey))
  );
  const last = isNewestFirst ? nodes[0] : nodes.at(-1);
  const lastKey = last.getAttribute('data-msg-key')||'';
  if(lastKey!==a.lastMessageId) {
    const idx=nodes.findIndex(n=>n.getAttribute('data-msg-key')===a.lastMessageId);
    lastMsgReason = `bili-key-mismatch count=${nodes.length} first=${firstKey} last=${tailKey} newestFirst=${isNewestFirst} idx=${idx} expected=${a.lastMessageId}`;
    return null;
  }
  const row=last.closest('[class*="_Msg_"]') || last.parentElement;
  if(!row) { lastMsgReason = 'bili-row-missing'; return null; }
  if(/_MsgIsMe_/.test(String(row.className||''))) { lastMsgReason = `bili-last-is-me key=${lastKey}`; return null; }
  return last;
}
if(op==='dm_read'||op==='dm_reply'){
  const msg=lastMessage();
  if(!msg)return fail('conversation-moved-on', lastMsgReason || 'conversation-moved-on');
  if(op==='dm_read'){
    if(!bili && scope.id==='imSaasContainerId'){
      const pc = douyinPeer(scope)?.msg.parsedContent;
      const text = typeof pc?.text === 'string' ? pc.text : '';
      if(!text){
        // 图片/表情包等无正文私信：只回原生类型提示（不给 URL/密钥/字节，也不猜正文）。
        const awe = Number(pc?.aweType);
        const kind = [500,501,507,508,510,514,516].includes(awe) ? 'sticker'
          : [2702,2703,2704].includes(awe) ? 'image'
          : (pc && pc.resource_url && pc.duration) ? 'voice'
          : (pc && pc.video && pc.video.vid) ? 'video-cover' : '';
        if(!kind)return fail('message-text-unavailable');
        const ack = kind === 'image' && !(pc.resource_url && (pc.resource_url.origin_url_list || []).length && pc.resource_url.skey) ? 'media-url-or-key-missing'
          : kind === 'sticker' && !(pc.url && (pc.url.url_list || []).length) ? 'media-url-missing' : 'media-fetch-unavailable';
        return {ok:true,data:{text:'',messageId:a.lastMessageId,taskId:a.taskId,source:'external',
          attachments:[{kind,status:'metadata-only',reason:ack}]}};
      }
      return {ok:true,data:{text:text.slice(0,4000),messageId:a.lastMessageId,taskId:a.taskId,source:'external'}};
    }
    const body=one(msg,'.msg-text,[data-e2e="msg-text"],[class*="_MsgText_"]') || (isRealBiliDm(scope) ? msg : null);
    if(!body)return fail('message-text-unavailable');
    return {ok:true,data:{text:body.textContent.slice(0,4000),messageId:a.lastMessageId,taskId:a.taskId,source:'external'}};
  }
}
const editor='textarea,[contenteditable="true"]';
const findEditor = sc => {
  if (isRealBiliDm(sc)) {
    const footer = one(sc, '[class*="_ChatFooter_"]');
    return footer ? one(footer, 'div.brt-editor[contenteditable="true"],textarea,[contenteditable="true"]') : null;
  }
  return one(sc, editor);
};
if(op==='comment_reply'&&!one(scope,editor)){
  const reply=one(scope,'.reply-btn,[data-e2e="comment-reply"]');
  if(!reply)return fail('reply-unavailable');
  reply.click();
  await new Promise(r=>setTimeout(r,250));
  if(scope!==target())return fail('target-changed');
}
if(op==='comment_post' && (scope.closest('[data-rpid],[data-comment-id]')||scope.querySelector('[data-reply-id],.reply-to')))return fail('reply-context-active');
const isRealDyComment = !bili && !chat && scope.matches('[data-e2e="comment-input"],.comment-input-inner-container');
// 抖音详情页默认未聚焦时无 contenteditable，需先点击激活 Draft.js 编辑器
if (isRealDyComment && !findEditor(scope)) {
  const trigger = scope.querySelector('span') || scope;
  trigger.click();
  for (let i = 0; i < 6 && !findEditor(scope); i++) await new Promise(r => setTimeout(r, 100));
  if (target() !== scope) return fail('target-changed');
}
const box=findEditor(scope);
const slate=!bili && (chat || isRealDyComment) && box?.matches('[data-slate-editor="true"],.public-DraftEditor-content,[contenteditable="true"]');
const value=()=>{
  if(slate && box.querySelector('[data-slate-string]')) return [...box.querySelectorAll('[data-slate-string]')].map(n=>n.textContent).join('').replace(/[\u200b\ufeff]/g,'');
  return (box.value ?? box.textContent ?? '').replace(/[\u200b\ufeff]/g,'');
};
if(!box || value().trim())return fail('editor-not-empty-or-missing');
if(slate && chat && (box.querySelector('[data-slate-void]') || /[\r\n]/.test(a.text)))return fail('slate-content-unconfirmed');
box.focus();
if(isRealDyComment){
  const dt = typeof DataTransfer !== 'undefined' ? new DataTransfer() : null;
  if(dt){
    dt.setData('text/plain', a.text);
    box.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true, composed: true }));
    await new Promise(r=>setTimeout(r,80));
  }
  if(value().trim() !== a.text.trim() && document.execCommand){
    document.execCommand('insertText', false, a.text);
  }
} else if(slate){
  if(document.activeElement!==box)return fail('slate-input-unavailable');
  const dt = typeof DataTransfer !== 'undefined' ? new DataTransfer() : null;
  if(dt){
    dt.setData('text/plain', a.text);
    box.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true, composed: true }));
    await new Promise(r=>setTimeout(r,80));
  }
  if(value().trim() !== a.text.trim()){
    if(!document.execCommand || !document.execCommand('insertText',false,a.text))return fail('slate-input-unavailable');
  }
} else {
if(box instanceof HTMLTextAreaElement)Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype,'value').set.call(box,a.text);
else box.textContent=a.text;
box.dispatchEvent(new InputEvent('input',{bubbles:true,inputType:'insertText',data:a.text}));
}
await new Promise(r=>setTimeout(r,200));
if(target()!==scope || findEditor(scope)!==box || value().trim()!==a.text.trim())return fail('draft-changed');
if(op==='dm_reply'&&!lastMessage())return fail('conversation-moved-on');
if(slate && chat && (!box.querySelector('[data-slate-string],[data-string="true"],.ace-line') || box.querySelector('[data-slate-void]')))return fail('slate-content-unconfirmed');
const submit=one(scope,chat?'button.send-btn,.send-button,[data-e2e="im-send-button"],[data-e2e="chat-send"],[class*="_MessageSendBox__Send_"] [class*="_MessageSendBox__SendBtn_"],.e2e-send-msg-btn':'.send-text,.reply-box-send,.comment-submit,[data-e2e="comment-submit"],[data-e2e="comment-post-btn"]');
if(submit && (['发送','发布','评论','回复'].includes(submit.textContent.trim()) || (isRealDyComment && submit.matches('[data-e2e="comment-post-btn"]')) || (!bili && chat && submit.matches('.e2e-send-msg-btn')))) return click(submit);
if(isRealDyComment){
  // 抖音详情页：.commentInput-right-ct 内空输入时仅 2 个可见图标 span（表情/@），输入后第 3 个 span（发送按钮）出现
  const rightCt = one(scope, '.commentInput-right-ct') || one(document, '.commentInput-right-ct');
  if(rightCt){
    const iconSpans = [...rightCt.querySelectorAll('span')].filter(s => visible(s) && s.querySelector('svg') && s.getBoundingClientRect().width >= 20);
    if(iconSpans.length >= 3) return click(iconSpans[iconSpans.length - 1]);
  }
}
return fail('send-button-unconfirmed');
