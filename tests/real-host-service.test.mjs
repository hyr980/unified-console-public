import fs from 'node:fs'
import path from 'node:path'
import {spawn,execFileSync} from 'node:child_process'
import {createInterface} from 'node:readline'
import zlib from 'node:zlib'
import {createTranscriptCollector} from '../host/plugin/lib/transcript-collector.mjs'
import assert from 'node:assert/strict'
import {openingResidentV2,passiveRecallV2,recordInjectedV2,captureSnapshotV2,captureStatusV2} from '../host/memory-v2-client/memory-v2-host-client.mjs'
const root=path.resolve('..')
const fixture=fs.mkdtempSync(path.join(root,'synthetic-host-'))
const service=path.join(root,'service-work','target','debug')
const host=path.join(root,'host-work','rust-target','debug')
const seed=JSON.parse(execFileSync(path.join(service,'examples','host_acceptance_fixture.exe'),[fixture],{encoding:'utf8'}))
const ready=path.join(fixture,'ready.txt')
const children=[]
const srv=spawn(path.join(service,'console-memory-v2-http.exe'),['--bind','127.0.0.1:0','--data-dir',path.join(fixture,'data'),'--anchor-dir',path.join(fixture,'anchor'),'--member','alice','--workspace',seed.workspace,'--workspace-host','codex','--workspace-session','synthetic-session','--allow-write','--allow-permanent','--auth-token','synthetic-host-token','--maintainer-grant','synthetic-grant','--maintainer-session','maint-session','--ready-file',ready],{env:{...process.env,UC_MEMORY_V2_ENABLE_ISOLATED_HOST_CAPTURE:'1'},stdio:['ignore','ignore','pipe']})
children.push(srv);let stderr='';srv.stderr.on('data',c=>stderr+=c)
const sleep=ms=>new Promise(r=>setTimeout(r,ms))
try {
 for(let i=0;i<200&&!fs.existsSync(ready);i++)await sleep(50)
 assert.ok(fs.existsSync(ready),stderr)
 const base=fs.readFileSync(ready,'utf8').trim()
 const port=new URL(base).port
 // All UC ancillary endpoints resolve to the same isolated real memory service;
 // the test harness never launches a supervisor, heartbeat or native host.
 const env={...process.env,UC_MEMORY_V2_BASE_URL:base,UC_MEMORY_V2_TOKEN:'synthetic-host-token',UC_MEMORY_V2_WORKSPACE:seed.workspace,CONSOLE_AGENT_ID:'alice',CONSOLE_DATA_ROOT:path.join(fixture,'host-data'),CONSOLE_MODELS_ROOT:path.join(fixture,'models'),CONSOLE_REPO_ROOT:path.join(root,'host-work'),UC_EXTENSIONS_DIR:path.join(fixture,'extensions'),CONSOLE_WORKSPACE:seed.workspace,CONSOLE_PORT:port,OFFICE_PORT:port,MEM3_PORT:port,MEDIA_PORT:port,GIT_PORT:port,CONSOLE_UNIFIED_RECALL:'1',CODEX_HOME:path.join(fixture,'codex-home'),CONSOLE_CODEX_STATE_DIR:path.join(fixture,'codex-state'),CONSOLE_CODEX_CONFIG:path.join(fixture,'codex.json'),CONSOLE_ANTIGRAVITY_CONFIG:path.join(fixture,'agy.json'),OFFICE_DATA_DIR:path.join(fixture,'office'),MEM3_DATA_DIR:path.join(fixture,'unused-old-memory')}
 Object.assign(process.env,env)
 for(const d of ['host-data','models','extensions','codex-home','codex-state','office','unused-old-memory'])fs.mkdirSync(path.join(fixture,d),{recursive:true})
 fs.writeFileSync(env.CONSOLE_CODEX_CONFIG,JSON.stringify({unifiedRecallEnabled:true,agentId:'alice'}))
 fs.writeFileSync(env.CONSOLE_ANTIGRAVITY_CONFIG,JSON.stringify({unifiedRecallEnabled:true,agentId:'alice'}))
 async function http(method,p,b){const r=await fetch(base+p,{method,headers:{authorization:'Bearer synthetic-host-token','content-type':'application/json'},body:b===undefined?undefined:JSON.stringify(b),redirect:'error'});return {status:r.status,data:await r.json()}}
 const rpcCli=(maint=false)=>{
  const c=spawn(path.join(host,'examples','isolated_host_acceptance.exe'),maint?['maint']:[],{env,stdio:['pipe','pipe','pipe']});children.push(c)
  let n=0;let errs='';c.stderr.on('data',b=>errs+=b)
  const lines=createInterface({input:c.stdout})[Symbol.asyncIterator]()
  return async(name,args={})=>{
   const id=++n;c.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method:'tools/call',params:{name,arguments:args}})+'\n')
   const timeout=new Promise((_,rej)=>setTimeout(()=>rej(Error('RPC timeout '+name+' '+errs)),20000).unref())
   const line=await Promise.race([lines.next(),timeout]);assert.ok(!line.done,errs)
   const r=JSON.parse(line.value);assert.equal(r.id,id)
   if(r.error)return {ok:false,rpcError:r.error}
   return r.result.structuredContent||JSON.parse(r.result.content[0].text)
  }
 }
 const call=rpcCli(),maint=rpcCli(true)
 const pm=await call('memory_write',{body:'synthetic resident opening orchid',prefix:'PM'})
 assert.equal(pm.ok,true,JSON.stringify(pm));assert.match(pm.id,/^PM-/)
 const st=await call('memory_write',{body:'synthetic orchid plan recall',prefix:'ST'})
 assert.equal(st.ok,true,JSON.stringify(st));assert.match(st.id,/^ST-/)
 const search=await call('memory_search',{query:'synthetic orchid plan recall',session:'synthetic-session',topK:2})
 assert.equal(search.ok,true,JSON.stringify(search));assert.equal(search.sessionApplied,false);assert.ok(search.items.length<=2);assert.match(JSON.stringify(search),/synthetic orchid plan recall/)
 const shortcut=await call('memory_call',{tool:'recall',args:{query:'synthetic orchid plan recall',session:'synthetic-session',limit:2,workspace:seed.workspace}})
 assert.equal(shortcut.ok,true,JSON.stringify(shortcut));assert.ok(shortcut.items.length<=2)
 const get=await call('memory_get',{id:st.id});assert.equal(get.ok,true,JSON.stringify(get));assert.match(JSON.stringify(get),/synthetic orchid plan recall/)
 assert.equal((await call('memory_get',{id:1})).ok,false)
 assert.equal((await call('memory_get',{title:'old title'})).ok,false)
 assert.equal((await call('memory_write',{body:'bad',workspace:'not-fixed'})).ok,false)
 const list=await call('memory_call',{tool:'memory_list',args:{query:'synthetic orchid plan',layer:'short_term'}})
 assert.equal(list.ok,true,JSON.stringify(list));assert.match(JSON.stringify(list),/synthetic orchid plan/)
 const edit=await call('memory_call',{tool:'memory_edit',args:{id:st.id,append:' extra'}})
 assert.equal(edit.ok,true,JSON.stringify(edit))
 const rawSearch=await call('memory_call',{tool:'transcript_search',args:{query:'synthetic original evidence'}})
 assert.equal(rawSearch.ok,true,JSON.stringify(rawSearch))
 assert.equal((await call('memory_call',{tool:'transcript_context',args:{}})).ok,false)
 console.log('PASS actual MCP memory_write/get/list/edit/raw search, numeric and title rejection, scope denial')
 const pool=await call('memory_call',{tool:'pool_write',args:{workspace:seed.workspace,kind:'fact',body:'synthetic pool evidence orchid'}})
 assert.equal(pool.ok,true,JSON.stringify(pool));assert.match(pool.id,/^ST-/)
 const ps=await call('memory_call',{tool:'pool_search',args:{workspace:seed.workspace,q:'synthetic pool evidence'}})
 assert.equal(ps.ok,true,JSON.stringify(ps));assert.match(JSON.stringify(ps),/synthetic pool evidence/)
 assert.equal((await call('memory_call',{tool:'pool_search',args:{workspace:seed.workspace,kind:'fact'}})).ok,false)
 console.log('PASS actual MCP explicit ST pool write/search, unsupported category query refused')
 const op=await openingResidentV2();assert.equal(op.ok,true,JSON.stringify(op));assert.match(op.text,/synthetic resident opening orchid/)
 const rec=await passiveRecallV2({text:'synthetic orchid plan recall',sessionId:'dsh-synth',turnId:'turn-1'})
 assert.equal(rec.ok,true,JSON.stringify(rec));assert.ok(rec.itemKeys.includes(st.id),JSON.stringify(rec))
 assert.equal((await recordInjectedV2({host:'dsh',sessionId:'dsh-synth',turnId:'turn-1',items:rec.items})).ok,true)
 console.log('PASS DSH actual HTTP resident/full/record')
 const raw=JSON.stringify({type:'session',version:4,id:'dsh-capture',cwd:seed.workspace})+'\n'+JSON.stringify({type:'user/message',seq:1,time:1797970087252,data:{id:'u1',source:{kind:'user'},content:'synthetic native record'}})+'\n'+JSON.stringify({type:'user/message',seq:2,time:1797970087251,data:{id:'u2',source:{kind:'user'},content:'synthetic before cutoff raw'}})+'\n'
 const cap=await captureSnapshotV2({host:'dsh',sessionId:'dsh-capture',sourceId:'dsh-capture',encoding:'zstd',snapshotBytes:zlib.zstdCompressSync(Buffer.from(raw))})
 assert.equal(cap.ok,true,JSON.stringify(cap)); assert.equal(cap.data.formalCommittedCursor,2)
 assert.equal((await captureStatusV2({host:'dsh',sessionId:'dsh-capture',sourceId:'dsh-capture'})).ok,true)
 const sessionsRoot=path.join(fixture,'dsh-sessions')
 const sid='dsh-collector'
 const dir=path.join(sessionsRoot,'ws',sid);fs.mkdirSync(dir,{recursive:true})
 const data=JSON.stringify({type:'session',version:4,id:sid,cwd:seed.workspace})+'\n'+JSON.stringify({type:'user/message',seq:1,time:1797970087252,data:{id:'u1',source:{kind:'user'},content:'synthetic collector record'}})+'\n'
 fs.writeFileSync(path.join(dir,'session.v4.jsonl.zstd'),zlib.zstdCompressSync(Buffer.from(data)))
 const collector=createTranscriptCollector({agentId:'alice',sessionsRoot,stateFile:path.join(fixture,'dsh-state.json'),archiveDir:path.join(fixture,'dsh-archive'),workspaceStorageFile:path.join(fixture,'workspace.json')})
 await collector.scanOnce()
 const state=await captureStatusV2({host:'dsh',sessionId:sid,sourceId:sid})
 assert.equal(state.ok,true,JSON.stringify(state));assert.equal(state.data.formalCommittedCursor,1)
 console.log('PASS DSH actual HTTP zstd capture/status and synthetic collector scan')
 for(const kind of ['extract','draft_fallback','consolidate','review'])assert.equal((await http('POST','/v2/maintenance/maintenance_inspect',{taskKind:kind})).status,200)
 const inspect=await maint('maint_status');assert.equal(inspect.ok,true,JSON.stringify(inspect))
 const canonicalBuckets=inspect.inspection.extract.buckets.filter(b=>b.member==='alice')
 assert.equal(canonicalBuckets.length,1,JSON.stringify(canonicalBuckets))
 assert.equal(canonicalBuckets[0].workspace,seed.workspaceId,JSON.stringify(canonicalBuckets))
 const rawScope=await http('POST','/v2/transcript/search',{query:'synthetic before cutoff raw'})
 assert.equal(rawScope.status,200,JSON.stringify(rawScope))
 assert.match(JSON.stringify(rawScope),/synthetic before cutoff raw/)
 console.log('PASS known path canonical WS-ID capture+recall+maintenance bucket; raw remains searchable')
 const claim=await maint('maint_claim',{kind:'extract',member:'alice',workspace:seed.workspaceId})
 assert.equal(claim.ok,true,JSON.stringify(claim));assert.ok(claim.plan.items.some(i=>i.id===seed.tx),JSON.stringify(claim))
 assert.ok(!claim.plan.items.some(i=>String(i.body).includes('before cutoff raw')),JSON.stringify(claim))
 const l=claim.lease
 const apply=await maint('maint_apply',{batchId:'synthetic-native-commit',leaseId:l.leaseId,fencingToken:l.fencingToken,member:'alice',workspace:seed.workspaceId,taskKind:'extract',decisionKind:'extract',reason:'synthetic acceptance',evidenceRefs:[seed.tx],items:claim.plan.items.map(({id,itemVersion})=>({id,itemVersion}))})
 assert.equal(apply.ok,true,JSON.stringify(apply));assert.ok(apply.newlyAppliedItems>=1,JSON.stringify(apply))
 assert.equal((await maint('maint_apply',{op:'release',leaseId:l.leaseId,fencingToken:l.fencingToken})).ok,true)
 assert.equal((await maint('maint_apply',{taskId:'legacy',token:'fake',result:{}})).ok,false)
 console.log('PASS actual dedicated MCP inspect/extract lease/plan/commit/release')
 const h=await call('memory_write',{domain:'handover',workspace:seed.workspace,body:'synthetic pinned handover'})
 assert.equal(h.ok,true,JSON.stringify(h));assert.match(h.id,/^HO-/)
 const tr=(tool,args)=>call('memory_call',{tool,args})
 const caps={supportsAutoSessionSwitch:true,supportsDirectBodyDelivery:true,supportsDeliveryAck:true,protocolTag:'synthetic-protocol',sourceIdentity:'synthetic-source'}
 const begun=await tr('handover_auto_begin',{transitionId:'synthetic-tr',purpose:'conversation',workspace:seed.workspace,id:h.id,capabilities:caps})
 assert.equal(begun.ok,true,JSON.stringify(begun))
 assert.equal((await tr('handover_session_get',{purpose:'conversation'})).binding.sessionId,'old-session')
 assert.equal((await tr('handover_auto_dispatch',{transitionId:'synthetic-tr',newSessionId:'new-session'})).ok,true)
 assert.equal((await tr('handover_session_get',{purpose:'conversation'})).binding.sessionId,'old-session')
 let ack={transitionId:'synthetic-tr',newSessionId:'new-session',id:h.id,versionNo:begun.transition.versionNo,protocolTag:'wrong',sourceIdentity:'synthetic-source'}
 assert.equal((await tr('handover_auto_confirm',ack)).ok,false)
 ack.protocolTag='synthetic-protocol'
 assert.equal((await tr('handover_auto_confirm',ack)).state,'rebound')
 assert.equal((await tr('handover_session_get',{purpose:'conversation'})).binding.sessionId,'new-session')
 console.log('PASS actual MCP auto-handover begin/dispatch/evidence-confirm/rebind; synthetic receipt only')
 async function hook(flag,input){return JSON.parse(execFileSync(path.join(host,'console-mcp.exe'),[flag],{env,input:JSON.stringify(input),encoding:'utf8',timeout:15000}))}
 const c=await hook('--codex-opening-hook',{hook_event_name:'SessionStart',session_id:'codex-synth-session',source:'startup'})
 assert.match(c.hookSpecificOutput.additionalContext,/synthetic resident opening orchid/)
 const ag=await hook('--antigravity-hook',{hook_event_name:'SessionStart',session_id:'agy-synth-session'})
 assert.match(ag.hookSpecificOutput.additionalContext,/synthetic resident opening orchid/)
 const cr=await hook('--codex-emotion-hook',{hook_event_name:'UserPromptSubmit',session_id:'codex-synth-session',turn_id:'turn-1',prompt:'synthetic orchid plan recall'})
 assert.match(cr.hookSpecificOutput.additionalContext,/synthetic orchid/)
 const observed=await http('POST','/v2/recall-api/current',{host:'codex',sessionId:'codex-synth-session',turnId:'turn-1'})
 assert.equal(observed.status,200,JSON.stringify(observed))
 assert.equal(observed.data.ok,true,JSON.stringify(observed))
 assert.ok(observed.data.items.some(i=>i.id===st.id||i.key===st.id),JSON.stringify(observed))
 assert.ok(!observed.data.items.some(i=>i.id.startsWith('TX-')),JSON.stringify(observed))
 console.log('PASS Codex hook record readback includes versioned memories, excludes raw TX')
 const ar=await hook('--antigravity-hook',{hook_event_name:'PreInvocation',session_id:'agy-synth-session',prompt:'synthetic orchid plan recall'})
 assert.match(ar.hookSpecificOutput.additionalContext,/synthetic orchid/)
 console.log('PASS actual Codex/AGY hook opening+recall (AGY no turnId, no record promised)')
 console.log('FIXTURE '+fixture)
} finally {for(const c of children.reverse())c.kill()}

