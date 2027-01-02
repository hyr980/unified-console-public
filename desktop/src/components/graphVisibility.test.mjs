import assert from 'node:assert/strict';
import test from 'node:test';
import {graphVisibleIds, graphScopeOptions, graphSearchText, isColdGraphNode} from './graphVisibility.ts';
const row=(id,member,workspace,tier='hot')=>Object.freeze({id,member,workspace,tier,displayId:`ST-20270101-${id}`,title:`title ${id}`,category:'memory',markdown:`content ${id}`,x:id/10,y:id/20,z:id/30,layoutLocked:true});
const rows=Object.freeze([row(1,'alice','one'),row(2,'bob','one'),row(3,'alice','two','cold'),row(4,'shared',''),row(5,'','')]);
const edges=Object.freeze([{src:1,dst:2},{src:1,dst:3},{src:4,dst:5}]);
const coords=rows.map(({id,x,y,z})=>[id,x,y,z]);
test('default is whole library; workspace and cold toggles are visibility masks, not layouts',()=>{
 const all=graphVisibleIds(rows,{workspace:null,showSunk:true});assert.deepEqual([...all],[1,2,3,4,5]);
 const byWorkspace=graphVisibleIds(rows,{workspace:'one',showSunk:true});assert.deepEqual([...byWorkspace],[1,2]);
 const cold=graphVisibleIds(rows,{workspace:null,showSunk:false});assert.deepEqual([...cold],[1,2,4,5]);
 const global=graphVisibleIds(rows,{workspace:'',showSunk:true});assert.deepEqual([...global],[4,5]);
 assert.deepEqual(rows.map(({id,x,y,z})=>[id,x,y,z]),coords);assert.equal(edges.length,3);
 assert.deepEqual([...graphVisibleIds(rows,{workspace:null,showSunk:true})],[1,2,3,4,5]);
 assert.deepEqual(edges.filter(e=>byWorkspace.has(e.src)&&byWorkspace.has(e.dst)),[edges[0]]);
});
test('workspace options distinguish all from global; metadata remains searchable',()=>{
 assert.deepEqual(graphScopeOptions(rows,'workspace'),['','one','two']);
 assert.ok(graphSearchText(rows[0]).includes('alice'));assert.ok(graphSearchText(rows[0]).includes('content 1'));
});

test('cold visibility never confuses archived or unknown heat with cold',()=>{
 const cold=row(8,'alice','one','cold');const archived={...row(9,'alice','one','hot'),status:'archived'};const unknown=row(10,'alice','one','unknown');
 assert.equal(isColdGraphNode(cold),true);assert.equal(isColdGraphNode(archived),false);assert.equal(isColdGraphNode(unknown),false);
 assert.deepEqual([...graphVisibleIds([cold,archived,unknown],{workspace:null,showSunk:false})],[9,10]);
});
