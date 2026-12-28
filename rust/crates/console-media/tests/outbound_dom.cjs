const {JSDOM}=require('jsdom'),fs=require('fs'),assert=require('node:assert/strict');
const src=fs.readFileSync(require('node:path').join(__dirname,'../src/outbound.js'),'utf8');
let n=0;
async function test(p,op,html,a,yes,url,mutate) {
 const dom=new JSDOM(html,{url,runScripts:'outside-only'});
 const w=dom.window;
 w.Element.prototype.getClientRects=()=>[{}];
 let clicks=0;
 w.document.addEventListener('click',e=>{e.preventDefault();if(e.target.matches('.final'))clicks++});
 if(mutate)mutate(w);
 const result=await w.eval('(async(p,op,a)=>{'+src+'})')(p,op,a)
 assert.equal(result.ok,yes,op+' '+JSON.stringify(result));assert.equal(clicks,+yes,op)
 if(yes){assert.equal(result.data.unverified,true);assert.equal(result.data.retry,false)}
 dom.window.close();n++;
}
(async()=>{
const reviewSource=fs.readFileSync(require('node:path').join(__dirname,'../src/inbound.js'),'utf8');
for(const [p,url,attr,id] of [['bili','https://member.bilibili.com/','data-bvid','BV1xx411c7mD'],['douyin','https://creator.douyin.com/','data-item-id','7123456789012345678']]){
  for(const [label,status] of [['审核中','reviewing'],['审核通过','approved'],['已退回','returned'],['审核不通过','rejected'],['未知',null],['重复',null]]){
    const row='<div '+attr+'="'+id+'"><span class="title">合成稿件</span><span class="status">'+(label==='重复'?'审核中':label)+'</span></div>';
    const dom=new JSDOM(label==='重复'?row+row:row,{url,runScripts:'outside-only'});
    const result=await dom.window.eval('(async(platform,scope,account,selfAccount)=>{'+reviewSource+'})')(p,'reviews','creator',null);
    assert.equal(result.data.records.length,status?1:0);
    if(status){assert.equal(result.data.records[0].status,status);assert.equal(result.data.records[0].task_id,id)}
    dom.window.close();n++;
  }
}
const slate='<div id="imSaasContainerId"><div data-message-server-id="781">入站</div><div contenteditable="true" data-slate-editor="true"><span data-slate-zero-width="z">&#xfeff;</span></div><button data-e2e="im-send-button" class="final">发送</button></div>';
const dm={account:'111',targetId:'222',targetType:'dm',text:'回复',lastMessageId:'781'};
for(const scenario of ['ok','wrong-peer','self','no-input','draft','switch']){
  await test('douyin','dm_reply',slate,dm,scenario==='ok','https://www.douyin.com/im',w=>{
    const row=w.document.querySelector('[data-message-server-id]');
    const message={conversationBizType:1,conversationId:scenario==='wrong-peer'?'0:0:111:333':'0:0:111:222',serverId:'781',sender:scenario==='self'?'111':'222'};
    row.__reactFiber$mock={memoizedProps:{message}};
    const box=w.document.querySelector('[data-slate-editor]');
    if(scenario==='draft')box.innerHTML='<span data-slate-string>已有草稿</span>';
    if(scenario!=='no-input')w.document.execCommand=(cmd,_,text)=>{
      assert.equal(cmd,'insertText');
      box.innerHTML='<span data-slate-string></span>';box.firstChild.textContent=text;
      if(scenario==='switch')message.conversationId='0:0:111:333';
      return true;
    };
  });
}
for(const p of ['bili','douyin']){
 const b=p==='bili',id=b?'BV1xx411c7mD':'1234567890',url='https://www.'+(b?'bilibili':'douyin')+'.com/video/'+id;
 const a={[b?'bvid':'itemId']:id,text:'hello <a> 世界',targetId:'54',rootId:'12'};
 const box='<textarea></textarea><button class="send-text final">发送</button>';
 const post='<div class="reply-box">'+box+'</div>';
 await test(p,'comment_post',post,a,true,url);
 await test(p,'comment_post',post,a,false,url+'1');
 await test(p,'comment_post',post+post,a,false,url);
 await test(p,'comment_reply','<div data-rpid="12">'+box+'</div>',a,true,url)
 await test(p,'comment_reply','<div data-rpid="14">'+box+'</div>',a,false,url)
 const im=b?'https://message.bilibili.com/':'https://www.douyin.com/chat';
 for(const type of ['dm','group']){
 const attr=type==='dm'?'data-user-id':'data-group-id';
 const panel='<div class="chat-container" '+attr+'="54"><textarea></textarea><button class="send-btn final">发送</button></div>';
 const m={...a,targetType:type};
 await test(p,type+'_send',panel,m,true,im)
 await test(p,'interact_share',panel,{...m,text:url},true,im)
 await test(p,'interact_share',panel,{...m,targetId:'42'},false,im)
 await test(p,type+'_send',panel,m,false,im,w=>w.document.addEventListener('input',()=>w.document.querySelector('div').setAttribute(attr,'999')))
 await test(p,type+'_send',panel,m,false,'https://example.org')
 }
 const ownerPanel='<div class="chat-container" data-user-id="54"><div data-msg-id="m1" data-sender-id="54"><span class="msg-text">hello</span></div><textarea></textarea><button class="send-btn final">发送</button></div>';
 const reply={...a,targetType:'dm',lastMessageId:'m1',taskId:'t1'};
 await test(p,'dm_reply',ownerPanel,reply,true,im);
 await test(p,'dm_reply',ownerPanel,{...reply,lastMessageId:'m2'},false,im);
 await test(p,'dm_reply',ownerPanel,reply,false,im,w=>w.document.addEventListener('input',()=>w.document.querySelector('[data-msg-id]').dataset.fromSelf='1'));
 await test(p,'dm_reply',ownerPanel.replace('data-msg-id=','data-via-phone="1" data-msg-id='),reply,false,im);
 const user=b?'https://space.bilibili.com/54':'https://www.douyin.com/user/54';
 for(const [op,label] of Object.entries({follow:'关注',unfollow:'取消关注',remove_follower:'移除粉丝',block_user:'拉黑'})){
   const profile='<div data-profile-id="54"><button class="final">'+label+'</button></div>';
   await test(p,op,profile,a,true,user);
   await test(p,op,profile,a,false,user+'9');
   await test(p,op,profile.replace('id="54"','id="55"'),a,false,user);
 }
 const source=fs.readFileSync(require('node:path').join(__dirname,'../../../../desktop/src-tauri/src/media/chat_attachment.js'),'utf8');
 const dom=new JSDOM('<div class="chat-container" data-user-id="54"><input type="file" accept="image/*"><button data-e2e="send-attachment">发送</button></div>',{url:im,runScripts:'outside-only'});
 const w=dom.window;
 w.Element.prototype.getClientRects=()=>[{}];
 const bind=w.eval('((origin,target,group,ext,mime,confirm)=>{'+source+'})');
 const check=(target,group,confirm)=>bind(w.location.origin,target,group,'png','image/png',confirm);
 const input=w.document.querySelector('input');
 assert.equal(check('54',false,null),input);
 assert(!check('55',false,null));assert(!check('54',true,null));
 let sent=0;w.document.querySelector('button').onclick=()=>sent++;
 Object.defineProperty(input,'files',{value:[{}]});
 assert(!check('55',false,input));assert.equal(sent,0);
 assert(check('54',false,input));assert.equal(sent,1);
 dom.window.close();n+=5;
 const creator=b?'https://member.bilibili.com':'https://creator.douyin.com';
 const draft='<form><input placeholder="标题" value="ok"><div class="upload-success"></div><button type="submit" class="final">投稿</button></form>';
 await test(p,'creation_submit',draft,{title:'ok'},true,creator)
 await test(p,'creation_submit',draft,{title:'wrong'},false,creator)
 if(b){
 const coin='<button class="video-coin"></button><div class="coin-dialog"><div data-amount="1" class="active"></div><button class="coin-btn final">确定</button></div>';
 await test(p,'interact_coin',coin,{...a,amount:1},true,url)
 await test(p,'interact_coin',coin,{...a,amount:2},false,url)
 // 真实 B 站私信页 DOM 夹具（2026-12-28 隔离 Chrome 只读核对）
 const realBiliDm=(activeId,msgCls,btnCls)=>`<div class="_SessionList_x"><div data-id="${activeId}" class="_SessionItem_a _SessionItemIsActive_b">peer</div></div><div class="_ChatWrap_x"><div class="_ChatContent_a"><div class="_MessageList_b"><div class="_Msg_c ${msgCls}"><div data-msg-key="7400000000000000001"><div class="_MsgText_d">对方真实消息</div></div></div></div></div><div class="_ChatFooter_e"><div class="brt-editor" contenteditable="true"></div><div class="_MessageSendBox__Send_f"><button class="_MessageSendBox__SendBtn_g ${btnCls} final">发送</button></div></div></div>`;
 const realReply={...a,targetId:'123456',targetType:'dm',lastMessageId:'7400000000000000001',taskId:'t-real'};
 await test('bili','dm_reply',realBiliDm('contact_123456','',''),realReply,true,im);
 await test('bili','dm_send',realBiliDm('contact_123456','',''),{...a,targetId:'123456',targetType:'dm'},true,im);
 await test('bili','dm_reply',realBiliDm('contact_999999','',''),realReply,false,im);
 await test('bili','dm_reply',realBiliDm('contact_123456','_MsgIsMe_',''),realReply,false,im);
 await test('bili','dm_reply',realBiliDm('contact_123456','','_IsDisabled_'),realReply,false,im);
 await test('bili','dm_reply',realBiliDm('contact_123456','',''),realReply,false,im,w=>w.document.addEventListener('input',()=>w.document.querySelector('[data-id]').setAttribute('data-id','contact_888888')));
 // dm_read 真实 B 站私信只读验证
 {
   const rdom=new JSDOM(realBiliDm('contact_123456','',''),{url:im,runScripts:'outside-only'});
   const rw=rdom.window;
   rw.Element.prototype.getClientRects=()=>[{}];
   const rres=await rw.eval('(async(p,op,a)=>{'+src+'})')('bili','dm_read',realReply);
   assert.equal(rres.ok,true,'real bili dm_read '+JSON.stringify(rres));
   assert.equal(rres.data.text,'对方真实消息');
   rdom.window.close();n++;
 }
 }
}
console.log(n,'PASS offline DOM checks')
})().catch(e=>{console.error(e);process.exitCode=1})

