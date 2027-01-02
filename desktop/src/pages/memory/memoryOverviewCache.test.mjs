import test from 'node:test';
import assert from 'node:assert/strict';
import { MemoryOverviewCache } from './memoryOverviewCache.ts';
test('same service graph is loaded once across remounts; explicit refresh and TTL reload', async () => {
 let clock=0,n=0;
 const c=new MemoryOverviewCache(300,()=>clock);const loader=async()=>({revision:++n});
 const [a,b]=await Promise.all([c.load('A',loader),c.load('A',loader)]);
 assert.equal(a,b);assert.equal(n,1);
 assert.equal(await c.load('A',loader),a);assert.equal(n,1);
 assert.equal((await c.load('A',loader,true)).revision,2);
 clock=301;assert.equal((await c.load('A',loader)).revision,3);
 assert.equal(c.peek('B'),undefined);assert.equal((await c.load('B',loader)).revision,4);
});
test('late graph response cannot replace another service instance', async () => {
 const c=new MemoryOverviewCache();let finish;
 const a=c.load('old',()=>new Promise(r=>{finish=r}));
 await Promise.resolve(); const b=await c.load('new',async()=>({id:'new'}));
 finish({id:'old'});await a;assert.equal(c.peek('new'),b);assert.equal(c.peek('old'),undefined);
 await assert.rejects(c.load('',async()=>1));
});

test('forced refresh supersedes in-flight reads even when they finish last', async () => {
  const cache = new MemoryOverviewCache();
  let finish;
  const stale = cache.load('fixture', () => new Promise(resolve => { finish = resolve; }));
  await Promise.resolve();
  const fresh = cache.load('fixture', async () => 'new', true);
  assert.notEqual(stale, fresh);
  assert.equal(await fresh, 'new');
  finish('old');
  await stale;
  assert.equal(cache.peek('fixture'), 'new');
});
