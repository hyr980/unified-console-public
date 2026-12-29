import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import { runInNewContext } from 'node:vm';
import { test } from 'node:test';

const bridge = readFileSync(new URL('./gemini_bridge.js', import.meta.url), 'utf8');
const url = 'https://gemini.google.com/agent';
const rootSelector = 'section[data-test-id="confirmation-action-card"]';
function element(text='', attrs={}) {
  const queries = new Map();
  return {
    textContent: text, isConnected: true, disabled: false, visible: true, clicks: 0,
    queries, querySelectorAll(s) { return queries.get(s) ?? []; },
    getAttribute(k) { return attrs[k] ?? null; },
    getClientRects() { return this.visible ? [{}] : []; },
    closest() { return null; },
    click() { this.clicks++; }
  };
}
function fixture({connector='Unified Console', action='查询状态', once='允许一次', buttonId='confirmation-secondary-button-1'}={}) {
  const document=element();
  document.readyState='complete';
  const card=element();
  const title=element(connector);
  title.closest=s=>s===rootSelector ? card : null;
  const summary=element(action);
  const disclosure=element();
  disclosure.queries.set('p > strong',[summary]);
  const row=element();
  const reject=element('不允许',{'data-test-id':'confirmation-secondary-button-0'});
  const button=element(once,{'data-test-id':buttonId});
  const always=element('始终允许',{'data-test-id':'confirmation-primary-button-0'});
  row.queries.set('button[type="button"]',[reject,button,always]);
  card.queries.set('h3[tabindex="-1"]',[title]);
  card.queries.set('div[role="button"][data-test-id="confirmation-body-disclosure"]',[disclosure]);
  card.queries.set('[data-test-id="confirmation-buttons-row"]',[row]);
  document.queries.set(rootSelector,[card]);
  const location=new URL(url);
  const run=(op,extra={}) => runInNewContext(bridge.replace('__UC_BRIDGE_REQUEST__',JSON.stringify({op,...extra})), {
    document,location,getComputedStyle:e=>({visibility:e.visible?'visible':'hidden',display:e.visible?'block':'none'})
  });
  return {run,document,location,card,title,summary,row,button,always,reject};
}

test('observes exact card, never clicks while observing; only exact once target clicks',()=>{
  const f=fixture();
  const result=f.run('observe_confirmation');
  assert.equal(result.state,'observed');
  assert.equal(result.card.connector,'Unified Console');
  assert.equal(result.card.summary,'查询状态');
  assert.equal(f.button.clicks,0);
  assert.equal(f.run('allow_confirmation',{expected:result.card}).state,'clicked');
  assert.equal(f.button.clicks,1);
  assert.equal(f.always.clicks,0);
  assert.equal(f.reject.clicks,0);
});
test('Google Tasks delete cannot be approved even with matching observed card',()=>{
  const f=fixture({connector:'Google Tasks',action:'删除任务'});
  const result=f.run('observe_confirmation');
  assert.equal(result.state,'observed');
  assert.equal(f.run('allow_confirmation',{expected:result.card}).state,'blocked');
  assert.equal(f.button.clicks,0);
});
test('never accepts permanent or disguised primary button, unknown card identity, or DOM drift',()=>{
  for (const args of [{once:'始终允许'},{buttonId:'confirmation-primary-button-0'},{connector:''},{action:''}]){
    const f=fixture(args);
    assert.equal(f.run('allow_confirmation',{expected:f.run('observe_confirmation').card}).state,'blocked');
    assert.equal(f.button.clicks,0);
  }
  const f=fixture();
  const expected=f.run('observe_confirmation').card;
  f.title.textContent='Other';
  assert.equal(f.run('allow_confirmation',{expected}).state,'blocked');
  assert.equal(f.button.clicks,0);
});
test('reject duplicate, disabled, and ambiguous targets',()=>{
  const f=fixture();
  f.row.queries.get('button[type="button"]').push(f.button);
  assert.equal(f.run('allow_confirmation',{expected:f.run('observe_confirmation').card}).state,'blocked');
  const g=fixture(); g.button.disabled=true;
  assert.equal(g.run('allow_confirmation',{expected:g.run('observe_confirmation').card}).state,'blocked');
  const h=fixture(); h.document.queries.get(rootSelector).push(h.card);
  assert.equal(h.run('observe_confirmation').state,'ambiguous');
  assert.equal(h.run('allow_confirmation',{expected:{}}).state,'ambiguous');
});
test('exact web origin and path only; visible approval means busy even without editor',()=>{
  const f=fixture(); const expected=f.run('observe_confirmation').card;
  assert.equal(f.run('probe').state,'busy');
  f.location.hash='#changed';
  assert.equal(f.run('allow_confirmation',{expected}).state,'unavailable');
  f.location.href='https://example.com/agent';
  assert.equal(f.run('observe_confirmation').state,'unavailable');
  assert.equal(f.button.clicks,0);
});
