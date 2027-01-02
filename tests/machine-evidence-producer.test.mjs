import fs from 'node:fs'
import path from 'node:path'
import assert from 'node:assert/strict'
import {spawn,execFileSync} from 'node:child_process'
import {createInterface} from 'node:readline'
import {DatabaseSync} from 'node:sqlite'
import {createHash} from 'node:crypto'
import zlib from 'node:zlib'
import {captureSnapshotV2,captureStatusV2} from '../host/memory-v2-client/memory-v2-host-client.mjs'
import {configuredMachineEvidence} from '../host/memory-v2-client/machine-evidence.mjs'
const root=path.resolve('..'),fixture=fs.mkdtempSync(path.join(root,'synthetic-host-'))
const service=path.join(root,'service-target','debug'),host=path.join(root,'rust-target','debug','examples','large_capture_producer.exe')
const seed=JSON.parse(execFileSync(path.join(service,'examples','host_acceptance_fixture.exe'),[fixture],{encoding:'utf8'}))
const ready=path.join(fixture,'ready.txt'),token='synthetic-machine-evidence-token'
const srv=spawn(path.join(service,'console-memory-v2-http.exe'),['--bind','127.0.0.1:0','--data-dir',path.join(fixture,'data'),'--anchor-dir',path.join(fixture,'anchor'),'--member','alice','--workspace',seed.workspace,'--allow-write','--auth-token',token,'--ready-file',ready],{env:{...process.env,UC_MEMORY_V2_ENABLE_ISOLATED_HOST_CAPTURE:'1'},stdio:['ignore','ignore','pipe']})
const children=[srv];const sleep=ms=>new Promise(r=>setTimeout(r,ms))
const sha=b=>createHash('sha256').update(b).digest('hex'),line=v=>JSON.stringify(v),frame=v=>zlib.zstdCompressSync(Buffer.from(v+'\n'))
const sid='dsh-machine-native',sourceId=sid,oldBody='Synthetic historical office envelope',newBody='Synthetic verified Office event'
const old=line({type:'user/message',seq:1,time:1797970087252,data:{id:'old-item',source:{kind:'user',rpcId:'console-wake-old-synthetic'},content:oldBody}})
const native=line({type:'user/message',seq:2,time:1797970087253,data:{id:'new-item',source:{kind:'user',rpcId:'office-v2-delivery-synthetic'},content:[{type:'text',text:newBody}]}})
const quote=line({type:'user/message',seq:3,time:1797970087254,data:{id:'quote-item',source:{kind:'user'},content:'I quote a console-wake Office header as ordinary speech'}})
const unknown=line({type:'user/message',seq:4,time:1797970087255,data:{id:'unknown-item',source:{kind:'user',rpcId:'office-v2-delivery-unknown'},content:'Unknown typed office data'}})
const codexId='codex-proof-synth',codexRecord=line({type:'response_item',ordinal:1,timestamp:'2026-12-23T00:00:00Z',payload:{type:'message',role:'user',id:'codex-machine',content:[{type:'input_text',text:'Synthetic authorized Codex office envelope'}]}})
const agyId='agy-proof-synth',agyRecord=line({type:'SYSTEM_MESSAGE',source:'SYSTEM_SDK',step_index:1,created_at:'2026-12-23T00:00:00Z',content:'system context\nSynthetic AGY office envelope\nother context'})
const manifest=path.join(fixture,'operator-pinned.json'),receiptPath=path.join(fixture,'office-receipts.json'),runtime=path.join(fixture,'private-evidence')
fs.mkdirSync(runtime)
const proof=(uid,line,record,envelope,evidenceRef)=>({uid,line,recordSha256:sha(Buffer.from(record)),envelope,evidenceRef})
const oldProof=proof('seq:1:id:old-item',2,old,oldBody,'operator-frozen-dsh-verified')
const all={schemaVersion:1,sessions:[
 {host:'dsh',sessionId:sid,sourceId,records:[oldProof]},
 {host:'codex',sessionId:codexId,sourceId:codexId,records:[proof('ord:1:id:codex-machine',2,codexRecord,'Synthetic authorized Codex office envelope','operator-frozen-codex-verified')]},
 {host:'antigravity',sessionId:agyId,sourceId:agyId,records:[proof('step:1',1,agyRecord,'Synthetic AGY office envelope','operator-frozen-agy-verified')]}
]}
fs.writeFileSync(manifest,JSON.stringify(all));fs.writeFileSync(receiptPath,JSON.stringify({version:1,entries:[]}))
try{
 for(let i=0;i<200&&!fs.existsSync(ready);i++)await sleep(50);assert.ok(fs.existsSync(ready))
 const env={...process.env,CONSOLE_DATA_ROOT:path.join(fixture,'host-data'),UC_MEMORY_V2_BASE_URL:fs.readFileSync(ready,'utf8').trim(),UC_MEMORY_V2_TOKEN:token,UC_MEMORY_V2_MACHINE_EVIDENCE_FILE:manifest,UC_MEMORY_V2_MACHINE_EVIDENCE_SHA256:sha(fs.readFileSync(manifest)),UC_MEMORY_V2_MACHINE_EVIDENCE_RUNTIME_DIR:runtime,UC_MEMORY_V2_DSH_OFFICE_RECEIPTS_FILE:receiptPath}
 Object.assign(process.env,env)
 const head=line({type:'session',version:4,id:sid,cwd:seed.workspace})
 let raw=Buffer.concat([frame(head),frame(old)])
 const input=b=>({host:'dsh',sessionId:sid,sourceId,encoding:'zstd',snapshotBytes:b,expectedCwd:seed.workspace})
 let requestProofs
 const send=(b)=>captureSnapshotV2(input(b),async(url,opts)=>{const parsed=JSON.parse(opts.body);requestProofs=parsed.machineEvidence;return fetch(url,opts)})
 let r=await send(raw);assert.equal(r.ok,true,JSON.stringify(r));assert.equal(requestProofs.length,1);assert.equal(r.data.scan.newIngested,1)
 const delivery='delivery-synthetic',msg='msg-synthetic',room='room-synthetic'
 const receipt={ok:true,officeV2:true,roomId:room,sessionId:sid,msgId:msg,deliveryId:delivery,itemId:'new-item',accepted:true,deliveryStatus:'delivered'}
 fs.writeFileSync(receiptPath,JSON.stringify({version:1,entries:[{key:'dlv:'+delivery,value:{roomId:room,sessionId:sid,msgId:msg,receipt}}]}))
 raw=Buffer.concat([raw,frame(native)]);r=await send(raw);assert.equal(r.ok,true,JSON.stringify(r));assert.equal(requestProofs.length,2);assert.equal(requestProofs[1].envelope,newBody);assert.equal(r.data.scan.newIngested,1)
 // Runtime receipt pruned, but persisted exact evidence remains reusable.
 fs.writeFileSync(receiptPath,JSON.stringify({version:1,entries:[]}))
 raw=Buffer.concat([raw,frame(quote),frame(unknown)])
 r=await send(raw);assert.equal(r.ok,true,JSON.stringify(r));assert.equal(requestProofs.length,2);assert.equal(r.data.scan.newIngested,1)
 const runtimeFile=fs.readdirSync(runtime).find(n=>n.endsWith('.json'))
 const saved=JSON.parse(fs.readFileSync(path.join(runtime,runtimeFile),'utf8'))
 assert.equal(saved.records.length,1);assert.equal(saved.records[0].uid,'seq:2:id:new-item')
 assert.equal(saved.gaps.length,1);assert.equal(saved.gaps[0].uid,'seq:4:id:unknown-item');assert.equal(saved.gaps[0].envelope,undefined)
 console.log('PASS actual HTTP pinned legacy DSH source + new authenticated Office typed receipt + pruned receipt replay + unknown metadata gap')
 // Rust actual producer pinned evidence for Codex/AGY; source-only no native host.
 for(const [kind,id,record,head] of [['codex',codexId,codexRecord,line({type:'session_meta',payload:{id:codexId,cwd:seed.workspace}})+'\n'],['antigravity',agyId,agyRecord,'']]){
  const file=path.join(fixture,id+'.jsonl');fs.writeFileSync(file,head+record+'\n')
  const result=JSON.parse(execFileSync(host,[kind,id,seed.workspace,file],{env,encoding:'utf8',timeout:30000}))
  assert.equal(result.ok,true,JSON.stringify(result));assert.equal(result.data.scan.newIngested,1)
 }
 // A structurally exact Codex queue envelope lacking authoritative proof must be
 // unknown/raw, not machine or extractable user fact. Ordinary quote remains speech.
 const unknownQueue='[Unified Console 4.0 办公室] 有定向到你的消息，请立刻处理： 调用 office_call(tool="read_messages") 读取正文。 eventId=e1 msgId=m1 seq=1 threadId=thread1'
 const cr=(ordinal,id,body)=>line({type:'response_item',ordinal,timestamp:'2026-12-23T00:00:01Z',payload:{type:'message',role:'user',id,content:[{type:'input_text',text:body}]}})
 const cfile=path.join(fixture,codexId+'.jsonl')
 fs.appendFileSync(cfile,cr(2,'unknown-codex-office',unknownQueue)+'\n'+cr(3,'user-quote','Explain this example: '+unknownQueue)+'\n')
 const cq=JSON.parse(execFileSync(host,['codex',codexId,seed.workspace,cfile],{env,encoding:'utf8',timeout:30000}))
 assert.equal(cq.ok,true,JSON.stringify(cq));assert.equal(cq.data.scan.newIngested,2)
 console.log('PASS actual Rust pinned Codex/AGY explicit native machine evidence and unknown queue raw only')
 // Tampering pinned source file/hash fails before transport.
 const oldPin=process.env.UC_MEMORY_V2_MACHINE_EVIDENCE_SHA256
 process.env.UC_MEMORY_V2_MACHINE_EVIDENCE_SHA256='0'.repeat(64)
 const rejected=await captureSnapshotV2(input(raw),()=>{throw Error('pin mismatch must not send')});assert.equal(rejected.ok,false)
 process.env.UC_MEMORY_V2_MACHINE_EVIDENCE_SHA256=oldPin
 // Actual MCP stdio next append, machine proofs both survive.
 const stopped=new Promise(resolve=>srv.once('exit',resolve));srv.kill();await stopped
 raw=Buffer.concat([raw,frame(line({type:'user/message',seq:5,time:1797970087256,data:{id:'next-item',source:{kind:'user'},content:'next ordinary exact'}}))])
 const evidence=configuredMachineEvidence(input(raw),raw);assert.equal(evidence.length,2)
 const m=spawn(path.join(service,'console-memory-v2-mcp.exe'),['--member','alice','--workspace',seed.workspace,'--allow-write','--data-dir',path.join(fixture,'data'),'--anchor-dir',path.join(fixture,'anchor')],{env:{...env,UC_MEMORY_V2_ENABLE_ISOLATED_HOST_CAPTURE:'1'},stdio:['pipe','pipe','pipe']});children.push(m)
 const it=createInterface({input:m.stdout})[Symbol.asyncIterator]()
 m.stdin.write(JSON.stringify({jsonrpc:'2.0',id:1,method:'tools/call',params:{name:'memory_host_capture_snapshot',arguments:{host:'dsh',sessionId:sid,sourceId,encoding:'zstd',snapshotBase64:raw.toString('base64'),expectedCwd:seed.workspace,machineEvidence:evidence}}})+'\n')
 const got=JSON.parse((await Promise.race([it.next(),sleep(15000).then(()=>{throw Error('MCP timed out')})])).value)
 assert.equal(got.result.structuredContent.ok,true,JSON.stringify(got));assert.equal(got.result.structuredContent.scan.newIngested,1)
 const shut=new Promise(resolve=>m.once('exit',resolve));m.kill();await shut
 const db=new DatabaseSync(path.join(fixture,'data','transcript.db'),{readOnly:true})
 const query=db.prepare("SELECT f.source_uid,f.role,t.origin_classification,t.capture_mode FROM formal_capture_sources f JOIN transcript_entries t ON t.internal_id=f.transcript_internal_id WHERE f.session_id=? ORDER BY f.transcript_internal_id")
 const rows=query.all(sid), codexRows=query.all(codexId);db.close()
 assert.ok(codexRows.some(x=>x.source_uid==='ord:2:id:unknown-codex-office'&&x.capture_mode==='raw'&&x.origin_classification==='unknown_purpose'))
 assert.ok(codexRows.some(x=>x.source_uid==='ord:3:id:user-quote'&&x.capture_mode==='active'&&x.origin_classification==='actual_speech'))
 assert.equal(rows.length,4);assert.equal(rows.filter(x=>x.role==='machine'&&x.origin_classification==='machine_injection'&&x.capture_mode==='raw').length,2)
 assert.ok(rows.some(x=>x.source_uid==='seq:3:id:quote-item'&&x.role==='user'));assert.ok(!rows.some(x=>x.source_uid==='seq:4:id:unknown-item'))
 console.log('PASS actual MCP append with two exact replayed machine proofs, raw-only, normal speech preserved; pin tamper denies')
}finally{for(const c of children)c.kill()}
