// UC Gemini /agent web adapter. Deliberately uses the visible composer/upload
// pipeline only; never reads cookies, intercepts network calls or opens a chat.
// The host passes one narrow operation at a time; no image bytes are retained.
(function(req) {
  if (location.origin !== 'https://gemini.google.com' || location.pathname !== '/agent' ||
      document.readyState !== 'complete') return { state:'unavailable' };
  const visible = el => !!el && (el.getClientRects().length > 0) &&
    getComputedStyle(el).visibility !== 'hidden' && getComputedStyle(el).display !== 'none';
  const all = (s, root=document) => Array.from(root.querySelectorAll(s));
  const confirmationCards = () => all('section[data-test-id="confirmation-action-card"]').filter(visible);
  // The displayed connector / action are observational data, never permission.
  // Only native-owner configuration authorizes an exact, restricted read-only pair.
  const clean = s => String(s ?? '').trim();
  const snapshot = card => {
    const titles = all('h3[tabindex="-1"]', card).filter(e => e.closest('section[data-test-id="confirmation-action-card"]') === card && visible(e));
    const disclosures = all('div[role="button"][data-test-id="confirmation-body-disclosure"]', card).filter(visible);
    const summaries = disclosures.length === 1 ? all('p > strong', disclosures[0]).filter(visible) : [];
    const rows = all('[data-test-id="confirmation-buttons-row"]', card).filter(visible);
    const buttons = rows.length === 1 ? all('button[type="button"]', rows[0]).filter(visible) : [];
    // Never truncate a string and then use the truncated value as authorization.
    const bounded = (str, max) => str.length <= max ? str : '';
    const connector = titles.length === 1 ? bounded(clean(titles[0].textContent), 120) : '';
    const summary = summaries.length === 1 ? bounded(clean(summaries[0].textContent), 160) : '';
    const descriptors = buttons.map(b => ({id: bounded(clean(b.getAttribute('data-test-id')), 80), text: bounded(clean(b.textContent), 80)}));
    return {connector, summary, buttons: descriptors.length <= 8 ? descriptors : []};
  };
  if (req.op === 'observe_confirmation' || req.op === 'allow_confirmation') {
    if (location.href !== 'https://gemini.google.com/agent') return {state:'unavailable'};
    const cards = confirmationCards();
    if (!cards.length) return {state:'none'};
    if (cards.length !== 1) return {state:'ambiguous'};
    const card = cards[0], observed = snapshot(card);
    if (req.op === 'observe_confirmation') return {state:'observed', card:observed};
    // Re-read immediately before click. Any DOM drift, duplicate or unknown
    // button is a hard stop, including a primary button disguised with safe text.
    const expected = req.expected;
    const safeActions = ['查询状态','获取状态','查看状态','读取状态','查询工具列表','列出工具','Get status','Read status','Check status','List tools'];
    if (!expected || !observed.connector || !safeActions.includes(observed.summary) ||
        observed.connector !== expected.connector || observed.summary !== expected.summary ||
        JSON.stringify(observed.buttons) !== JSON.stringify(expected.buttons)) return {state:'blocked'};
    const targetId = 'confirmation-secondary-button-1';
    const rows = all('[data-test-id="confirmation-buttons-row"]', card).filter(visible);
    if (rows.length !== 1) return {state:'blocked'};
    const buttons = all('button[type="button"]', rows[0]).filter(visible);
    const targets = buttons.filter(b => b.getAttribute('data-test-id') === targetId);
    if (targets.length !== 1) return {state:'blocked'};
    const target = targets[0];
    if (!target.isConnected || target.disabled || target.getAttribute('aria-disabled') === 'true' ||
        target.closest('[inert]') || !visible(target) ||
        !['允许一次','Allow once'].includes(clean(target.textContent)) ||
        target.getAttribute('data-test-id') === 'confirmation-primary-button-0') return {state:'blocked'};
    target.click();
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
