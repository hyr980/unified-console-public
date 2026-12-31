// UC Gemini /agent web adapter. Deliberately uses the visible composer/upload
// pipeline only; never reads cookies, intercepts network calls or opens a chat.
// The host passes one narrow operation at a time; no image bytes are retained.
(function(req) {
  if (location.origin !== 'https://gemini.google.com' || location.pathname !== '/agent' ||
      document.readyState !== 'complete') return { state:'unavailable' };
  const visible = el => !!el && (el.getClientRects().length > 0) &&
    getComputedStyle(el).visibility !== 'hidden' && getComputedStyle(el).display !== 'none';
  const all = (s, root=document) => Array.from(root.querySelectorAll(s));
  const cardSelector = 'section[data-test-id="confirmation-action-card"]';
  const decisionId = /^confirmation-(?:primary|secondary)-button-\d+$/;
  const clean = s => String(s ?? '').trim();
  const enabledButton = b => !!b && b.isConnected && !b.disabled && b.getAttribute('aria-disabled') !== 'true' && !b.closest('[inert]') && visible(b);
  const rowsFor = card => all('[data-test-id="confirmation-buttons-row"]', card).filter(visible);
  const decisionButtons = card => {
    const rows = rowsFor(card);
    if (rows.length !== 1) return [];
    return all('button[type="button"]', rows[0]).filter(b=>visible(b) && decisionId.test(clean(b.getAttribute('data-test-id'))));
  };
  // Answered cards can remain visible forever; only unanswered or structurally
  // uncertain cards block the composer. Disclosure and copy buttons are not decisions.
  const confirmationCards = () => all(cardSelector).filter(visible).filter(card=>{
    const buttons = decisionButtons(card);
    return buttons.length === 0 || buttons.some(enabledButton);
  });
  const bounded = (str, max) => str.length <= max ? str : '';
  const snapshot = card => {
    const titles = all('h3[tabindex="-1"]', card).filter(e => e.closest(cardSelector) === card && visible(e));
    const disclosures = all('div[role="button"][data-test-id="confirmation-body-disclosure"]', card).filter(visible);
    const summaries = disclosures.length === 1 ? all('p > strong', disclosures[0]).filter(visible) : [];
    const rows = rowsFor(card);
    const buttons = rows.length === 1 ? all('button[type="button"]', rows[0]).filter(visible) : [];
    const connector = titles.length === 1 ? bounded(clean(titles[0].textContent), 120) : '';
    const summary = summaries.length === 1 ? bounded(clean(summaries[0].textContent), 160) : '';
    const descriptors = buttons.map(b => ({id: bounded(clean(b.getAttribute('data-test-id')), 80), text: bounded(clean(b.textContent), 80), enabled: enabledButton(b)}));
    return {connector, summary, style:bounded(clean(card.getAttribute('data-card-style')), 80), buttons: descriptors.length <= 8 ? descriptors : []};
  };
  // Select explicit, unique consent labels in a real confirmation card; button
  // count and index are not authorization. Permanent grants are excluded.
  const targetIdFor = card => {
    const b = card.buttons;
    if (!b.length || b.length > 8 || new Set(b.map(x=>x.id)).size !== b.length || b.some(x=>!decisionId.test(x.id) || !x.text)) return '';
    const reject = b.filter(x=>['不允许',"Don't allow",'Deny'].includes(x.text));
    if(reject.length !== 1 || !reject[0].enabled) return '';
    const once = b.filter(x=>x.enabled && ['允许一次','Allow once'].includes(x.text));
    if (once.length === 1 && once[0].id.startsWith('confirmation-secondary-button-')) return once[0].id;
    // Recognized consent cards may acquire more decision buttons or new indices.
    // Plain Allow is accepted only when unambiguous and not alongside a permanent grant.
    if (once.length === 0 && ['permission','draftApproval'].includes(card.style) &&
        !b.some(x=>['始终允许','Always allow','Always Allow'].includes(x.text))) {
      const allow=b.filter(x=>x.enabled && ['允许','Allow'].includes(x.text));
      if(allow.length===1) return allow[0].id;
    }
    return '';
  };
  if (req.op === 'observe_confirmation' || req.op === 'allow_confirmation') {
    if (location.href !== 'https://gemini.google.com/agent') return {state:'unavailable'};
    const cards = confirmationCards();
    if (!cards.length) return {state:'none'};
    // Identical parallel requests are distinct DOM nodes. Keep identity across
    // evaluations without retaining detached cards or changing the visible DOM.
    const key = Symbol.for('uc.gemini.confirmations');
    const states = document[key] ??= new WeakMap();
    const pending = cards.filter(c => !states.get(c)?.clicked);
    if (!pending.length) return {state:'none'};
    const actionable = c => {
      const id = targetIdFor(snapshot(c));
      return id && decisionButtons(c).some(b => b.getAttribute('data-test-id') === id &&
        !b.getAttribute('aria-haspopup') && !b.getAttribute('aria-expanded'));
    };
    const card = req.op === 'observe_confirmation'
      ? pending.find(actionable) ?? pending[0]
      : pending.find(c => states.get(c)?.token === req.expected?.token);
    if (!card || pending.indexOf(card) !== pending.lastIndexOf(card)) return {state:'ambiguous'};
    if (!states.has(card)) states.set(card, {token:crypto.randomUUID(), clicked:false});
    const state = states.get(card);
    const observed = {...snapshot(card), token:state.token};
    if (req.op === 'observe_confirmation') return {state:'observed', card:observed};
    const expected = req.expected;
    // Never guess if card or button shape changed between observation and action.
    if (!expected || expected.token!==state.token || observed.connector!==expected.connector || observed.summary!==expected.summary || observed.style!==expected.style || !Array.isArray(expected.buttons) || observed.buttons.length!==expected.buttons.length || observed.buttons.some((b,i)=>b.id!==expected.buttons[i]?.id || b.text!==expected.buttons[i]?.text || b.enabled!==expected.buttons[i]?.enabled)) return {state:'blocked'};
    const id=targetIdFor(observed);
    if(!id) return {state:'blocked'};
    const targets=decisionButtons(card).filter(b=>b.getAttribute('data-test-id')===id);
    if(targets.length!==1 || !enabledButton(targets[0]) || targets[0].getAttribute('aria-haspopup') || targets[0].getAttribute('aria-expanded')) return {state:'blocked'};
    state.clicked=true;
    targets[0].click();
    return {state:'clicked'};
  }
  const editables = all('rich-textarea [contenteditable="true"], [contenteditable="true"][role="textbox"], textarea, [contenteditable="true"]')
    .filter(e=>visible(e) && !e.closest('[role="dialog"], [role="search"]') &&
      !String(e.className).includes('ql-clipboard'));
  const leaf = editables.filter(e=>!editables.some(x=>x!==e && e.contains(x)));
  if (leaf.length !== 1) return {state:confirmationCards().length ? 'busy' : 'unavailable', editors:leaf.length};
  const editor=leaf[0];
  const text=()=>String(editor.value ?? editor.innerText ?? '').replace(/\u200b/g,'').trim();
  const norm=s=>String(s??'').replace(/\s+/g,' ').trim();
  const label=e=>[e.getAttribute('aria-label'),e.getAttribute('title'), e.getAttribute('data-testid'),e.textContent].filter(Boolean).join(' ').trim();
  const generating=()=>confirmationCards().length > 0 || all('button,[role="button"],[role="progressbar"],[aria-busy="true"]').some(e=>visible(e) &&
    (/stop response|stop generating|停止生成|停止回答|停止回复|正在处理(?:中)?|stop task|停止任务/i.test(label(e)) ||
     (e.getAttribute('aria-busy')==='true' && !e.contains(editor)))) ||
    all('span,button,[role="status"]').some(e=>visible(e) && /^正在处理(?:中)?$|^Processing$/.test((e.textContent||'').trim()));
  let composer=editor.closest('input-container,input-area-v2,agent-input,agent-composer,form');
  if (!composer) {
    composer=editor;
    for(let i=0;i<7 && composer.parentElement;i++){
      const p=composer.parentElement;
      if(p===document.body || p.getBoundingClientRect().height>600) break;
      composer=p;
      if(all('button,[role="button"]',p).some(e=>visible(e)&&/send|submit|发送|提交|arrow_upward/i.test(label(e)))) break;
      if(all('button,[role="button"]',p).length>=2) break;
    }
  }
  const findSend=()=>all('button,[role="button"],gem-icon-button',composer)
    .filter(visible).find(e=>!e.disabled&&e.getAttribute('aria-disabled')!=='true' &&
      /^(send( message)?|submit|发送(消息)?|提交|arrow_upward)$/i.test(label(e)) ||
      visible(e) && !e.disabled && e.getAttribute('aria-disabled')!=='true' &&
      /(^|\s)(send message|send prompt|发送消息|发送提示|arrow_upward)(\s|$)/i.test(label(e))) || null;
  const attachNodes=()=>all('[data-testid*="attachment"],[data-test-id*="attachment"],[class*="attachment-preview"],[class*="file-preview"],[class*="file-chip"],img,video',composer)
    .filter(e=>visible(e)&&!e.closest('button[aria-label*="avatar"],button[aria-label*="头像"]') &&
      (e.tagName!=='IMG'||e.getBoundingClientRect().width>=24));
  const uploadsBusy=()=>all('[role="progressbar"],mat-progress-spinner,[class*="spinner"],[aria-busy="true"]',composer).some(visible);
  const state=()=>({state:generating()?'busy':(text()||attachNodes().length)?'draft':'ready',
    attached:attachNodes().length, hidden:document.visibilityState==='hidden'});
  if(req.op==='probe') return state();
  // Only exact host-selected instance with an untouched draft can be prepared.
  if(req.op==='prepare'){
    const s=state();
    if(s.state!=='ready') return s;
    if(req.images.length){
      const dt=new DataTransfer();
      for(const [i,image] of req.images.entries()){
        const bin=atob(image.data),bytes=new Uint8Array(bin.length);
        for(let j=0;j<bin.length;j++)bytes[j]=bin.charCodeAt(j);
        const ext=image.mimeType.split('/')[1].replace('jpeg','jpg');
        dt.items.add(new File([bytes], 'uc-'+req.id.replace(/[^a-zA-Z0-9_-]/g,'-')+'-'+i+'.'+ext,{type:image.mimeType}));
      }
      const inputs=all('input[type="file"]',composer).filter(e=>!e.disabled && (!e.accept||/image|video|audio|\*/i.test(e.accept)));
      if(inputs.length===1){
        inputs[0].files=dt.files;
        inputs[0].dispatchEvent(new Event('change',{bubbles:true,composed:true}));
      }else{
        editor.dispatchEvent(new ClipboardEvent('paste',{clipboardData:dt,bubbles:true,cancelable:true,composed:true}));
      }
    }
    const q=editor.closest('rich-textarea')?.__quill;
    const dt=new DataTransfer(); dt.setData('text/plain',req.text);
    const ev=new ClipboardEvent('paste',{clipboardData:dt,bubbles:true,cancelable:true,composed:true});
    editor.dispatchEvent(ev);
    if(norm(text())!==norm(req.text)){
      // Framework-supported editor model or native input setter (empty draft only).
      if(!text() && q){q.setText(req.text);}
      else if(!text() && editor instanceof HTMLTextAreaElement){
        const setter=Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype,'value')?.set;
        setter?.call(editor,req.text); editor.dispatchEvent(new InputEvent('input',{bubbles:true,inputType:'insertText',data:req.text}));
      }
    }
    return {state:norm(text())===norm(req.text)?'prepared':'uncertain'};
  }
  if(req.op==='check'){
    if(norm(text())!==norm(req.text)) return {state:'uncertain'};
    if(generating()) return {state:'busy'};
    if(req.count>0 && (attachNodes().length<req.count || uploadsBusy())) return {state:'uploading'};
    return {state:findSend()?'prepared':'uploading'};
  }
  if(req.op==='send'){
    if(norm(text())!==norm(req.text)||generating()||(req.count>0&&(attachNodes().length<req.count||uploadsBusy()))) return {state:'uncertain'};
    const send=findSend(); if(!send) return {state:'uncertain'};
    const host=send.closest('gem-icon-button') || send;
    host.click();
    return {state:'clicked'};
  }
  if(req.op==='confirm'){
    const marker=req.marker;
    // Never accept clearing the draft alone; require the unique new turn marker
    // outside the composer. Only the boolean crosses into native code.
    const hits=all('user-query,[data-message-author-role="user"],[data-message-author="user"],[class*="user-query"],[class*="user-message"],[class*="query-text"],[role="log"]')
      .some(e=>!composer.contains(e)&&norm(e.textContent).includes(marker));
    if(hits && !text()) return {state:'sent'};
    return {state:'waiting'};
  }
  return {state:'unavailable'};
})(__UC_BRIDGE_REQUEST__)
