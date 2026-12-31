import { randomUUID } from 'node:crypto';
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
function fixture({connector='Unified Console', action='查询状态', once='允许一次', buttonId='confirmation-secondary-button-1', style='permission'}={}) {
  const document=element();
  document.readyState='complete';
  const card=element('',{'data-card-style':style});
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
    document,location,crypto:{randomUUID},getComputedStyle:e=>({visibility:e.visible?'visible':'hidden',display:e.visible?'block':'none'})
  });
  return {run,document,location,card,title,summary,row,button,always,reject};
}

test('observes without clicking; only exact once target, independent of action text',()=>{
  const f=fixture({connector:'Synthetic connector',action:'Synthetic write'});
  const result=f.run('observe_confirmation');
  assert.equal(result.state,'observed'); assert.equal(f.button.clicks,0);
  assert.equal(f.run('allow_confirmation',{expected:result.card}).state,'clicked');
  assert.equal(f.button.clicks,1); assert.equal(f.always.clicks,0); assert.equal(f.reject.clicks,0);
  const g=fixture({connector:'',action:'',buttonId:'confirmation-secondary-button-2'});
  assert.equal(g.run('allow_confirmation',{expected:g.run('observe_confirmation').card}).state,'clicked');
});
test('plain Allow in known consent cards, independent of button count; not permanent',()=>{
  const f=fixture({once:'Allow',buttonId:'confirmation-primary-button-0'});
  f.row.queries.set('button[type="button"]',[f.reject,f.button]);
  assert.equal(f.run('allow_confirmation',{expected:f.run('observe_confirmation').card}).state,'clicked');
  const actual=fixture({once:'允许',buttonId:'confirmation-primary-button-0',style:'draftApproval'});
  actual.row.queries.set('button[type="button"]',[actual.reject,actual.button]);
  const observed=actual.run('observe_confirmation').card;
  assert.equal(actual.run('allow_confirmation',{expected:observed}).state,'clicked');
  assert.equal(actual.button.clicks,1); assert.equal(actual.reject.clicks,0); assert.equal(actual.always.clicks,0);
  const unknown=fixture({once:'允许',buttonId:'confirmation-primary-button-0',style:'unknown'});
  unknown.row.queries.set('button[type="button"]',[unknown.reject,unknown.button]);
  assert.equal(unknown.run('allow_confirmation',{expected:unknown.run('observe_confirmation').card}).state,'blocked');
  const richer=fixture({once:'允许',buttonId:'confirmation-primary-button-0',style:'draftApproval'});
  richer.row.queries.set('button[type="button"]',[richer.reject,richer.button,element('Other',{'data-test-id':'confirmation-secondary-button-1'})]);
  assert.equal(richer.run('allow_confirmation',{expected:richer.run('observe_confirmation').card}).state,'clicked');
  const moved=fixture({once:'允许',buttonId:'confirmation-primary-button-3',style:'draftApproval'});
  moved.row.queries.set('button[type="button"]',[moved.reject,moved.button,element('Other',{'data-test-id':'confirmation-secondary-button-2'})]);
  assert.equal(moved.run('allow_confirmation',{expected:moved.run('observe_confirmation').card}).state,'clicked');
  const ambiguous=fixture({once:'允许',buttonId:'confirmation-primary-button-0',style:'draftApproval'});
  ambiguous.row.queries.set('button[type="button"]',[ambiguous.reject,ambiguous.button,element('允许',{'data-test-id':'confirmation-primary-button-3'})]);
  assert.equal(ambiguous.run('allow_confirmation',{expected:ambiguous.run('observe_confirmation').card}).state,'blocked');
  const g=fixture({once:'Allow',buttonId:'confirmation-primary-button-0'});
  assert.equal(g.run('allow_confirmation',{expected:g.run('observe_confirmation').card}).state,'blocked');
  const h=fixture({once:'始终允许'});
  assert.equal(h.run('allow_confirmation',{expected:h.run('observe_confirmation').card}).state,'blocked');
  assert.equal(h.always.clicks,0); assert.equal(h.button.clicks,0);
});
test('never accepts unknown primary, multiple active cards, duplicate or disabled target, DOM drift',()=>{
  const f=fixture({buttonId:'confirmation-primary-button-1'});assert.equal(f.run('allow_confirmation',{expected:f.run('observe_confirmation').card}).state,'blocked');
  const g=fixture();g.row.queries.get('button[type="button"]').push(g.button);assert.equal(g.run('allow_confirmation',{expected:g.run('observe_confirmation').card}).state,'blocked');
  const h=fixture();h.button.disabled=true;assert.equal(h.run('allow_confirmation',{expected:h.run('observe_confirmation').card}).state,'blocked');
  const i=fixture();i.document.queries.get(rootSelector).push(i.card);assert.equal(i.run('observe_confirmation').state,'ambiguous');
  const j=fixture();const exp=j.run('observe_confirmation').card;j.title.textContent='Drift';assert.equal(j.run('allow_confirmation',{expected:exp}).state,'blocked');
});
test('visible answered cards with disabled decision buttons do not block wake, disclosure remains enabled',()=>{
  const f=fixture();assert.equal(f.run('probe').state,'busy');
  for(const b of [f.reject,f.button,f.always]) b.disabled=true;
  assert.equal(f.run('observe_confirmation').state,'none'); assert.equal(f.run('probe').state,'unavailable');
  const g=fixture();g.card.queries.delete('[data-test-id="confirmation-buttons-row"]');assert.equal(g.run('probe').state,'busy');
});
test('exact origin and path only',()=>{
  const f=fixture();const expected=f.run('observe_confirmation').card;f.location.hash='#changed';assert.equal(f.run('allow_confirmation',{expected}).state,'unavailable');
  f.location.href='https://example.com/agent';assert.equal(f.run('observe_confirmation').state,'unavailable');assert.equal(f.button.clicks,0);
});

test('parallel identical requests, stale click and continuous arrivals',()=>{
  const f=fixture(), g=fixture(), h=fixture({connector:'Other'});
  const cards=f.document.queries.get(rootSelector);
  cards.unshift(fixture({once:'Always allow'}).card);
  cards.push(g.card);
  const first=f.run('observe_confirmation').card;
  const click=expected=>f.run('allow_confirmation',{expected}).state;
  assert.equal(click(first),'clicked');
  assert.notEqual(click(first),'clicked');
  cards.push(h.card);
  for(const next of [g,h]){
    assert.equal(click(f.run('observe_confirmation').card),'clicked');
    assert.equal(next.button.clicks,1);
    assert.equal(next.always.clicks,0);
  }
  assert.equal(f.button.clicks,1);
  assert.equal(click(f.run('observe_confirmation').card),'blocked');
});
