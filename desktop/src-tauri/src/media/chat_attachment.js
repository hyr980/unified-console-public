// Called only after per-file approval. Never pass the local path into the page.
if (window !== top || location.origin !== origin || !/^[A-Za-z0-9_-]{1,200}$/.test(target)) return null;
const attr=group?'data-group-id':'data-user-id';
const panels=Array.from(document.querySelectorAll('.chat-container,[data-chat-id],[data-e2e="chat-panel"]'))
  .filter(el=>el.getAttribute(attr)===target && el.getClientRects().length);
if(panels.length!==1)return null;
const panel=panels[0];
if(!confirm && panel.querySelector('[data-pending-attachment],.upload-preview,.file-preview'))return null;
if([...panel.querySelectorAll('textarea,[contenteditable="true"]')].some(box=>(box.value??box.textContent).trim()))return null;
const inputs=[...panel.querySelectorAll('input[type=file]')].filter(el=>{
  if(el.disabled || el.webkitdirectory || el.files.length!==(confirm?1:0))return false;
  const list=el.accept.toLowerCase().split(',').map(x=>x.trim());
  return !el.accept || list.includes('*/*') || list.includes('.'+ext) || list.includes(mime) || list.includes(mime.split('/')[0]+'/*');
});
if(inputs.length!==1)return null;
if(!confirm)return inputs[0];
if(inputs[0]!==confirm)return false;
const buttons=[...panel.querySelectorAll('[data-e2e="send-attachment"],.file-preview .send-btn,.upload-preview .send-btn')]
  .filter(b=>b.getClientRects().length&&!b.disabled&&b.textContent.trim()==='发送');
if(buttons.length!==1)return false;
buttons[0].click();
return true;
