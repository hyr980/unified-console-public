import fs from 'node:fs'
import path from 'node:path'
import assert from 'node:assert/strict'
import {spawn,execFileSync} from 'node:child_process'
import {DatabaseSync} from 'node:sqlite'
import {randomBytes,createHash} from 'node:crypto'
import zlib from 'node:zlib'
import {captureSnapshotV2,captureStatusV2,SNAPSHOT_RAW_MAX} from '../host/memory-v2-client/memory-v2-host-client.mjs'
import {createTranscriptCollector} from '../host/plugin/lib/transcript-collector.mjs'
const root=path.resolve('..')
const fixture=fs.mkdtempSync(path.join(root,'synthetic-host-'))
const service=path.join(root,'service-target','debug')
const host=path.join(root,'rust-target','debug','examples','large_capture_producer.exe')
const seed=JSON.parse(execFileSync(path.join(service,'examples','host_acceptance_fixture.exe'),[fixture],{encoding:'utf8'}))
const ready=path.join(fixture,'ready.txt'), token='synthetic-large-producer-token';
const srv=spawn(path.join(service,'console-memory-v2-http.exe'),['--bind','127.0.0.1:0','--data-dir',path.join(fixture,'data'),'--anchor-dir',path.join(fixture,'anchor'),'--member','alice','--workspace',seed.workspace,'--allow-write','--auth-token',token,'--ready-file',ready],{env:{...process.env,UC_MEMORY_V2_ENABLE_ISOLATED_HOST_CAPTURE:'1'},stdio:['ignore','ignore','pipe']})
let stderr='';srv.stderr.on('data',c=>stderr+=c)
const sleep=ms=>new Promise(r=>setTimeout(r,ms))
const line=v=>JSON.stringify(v)+'\n'
const sha=b=>createHash('sha256').update(b).digest('hex')
try {
 for(let i=0;i<200&&!fs.existsSync(ready);i++)await sleep(50)
 assert.ok(fs.existsSync(ready),stderr)
 const base=fs.readFileSync(ready,'utf8').trim()
 const env={...process.env,UC_MEMORY_V2_BASE_URL:base,UC_MEMORY_V2_TOKEN:token,UC_MEMORY_V2_WORKSPACE:seed.workspace,CONSOLE_AGENT_ID:'alice',CONSOLE_DATA_ROOT:path.join(fixture,'host-data'),CONSOLE_MODELS_ROOT:path.join(fixture,'models'),CONSOLE_REPO_ROOT:path.join(root,'host-work'),CONSOLE_WORKSPACE:seed.workspace,CODEX_HOME:path.join(fixture,'codex-home'),CONSOLE_CODEX_STATE_DIR:path.join(fixture,'codex-state'),CONSOLE_CODEX_CONFIG:path.join(fixture,'codex.json'),CONSOLE_CODEX_TRANSCRIPT_STATE:path.join(fixture,'codex-collector-state.json'),CONSOLE_ANTIGRAVITY_CONFIG:path.join(fixture,'agy.json'),CONSOLE_ANTIGRAVITY_SUMMARIES_DB:path.join(fixture,'summaries.sqlite')}
 Object.assign(process.env,env)
 for(const d of ['host-data','models','codex-home','codex-state'])fs.mkdirSync(path.join(fixture,d),{recursive:true})
 fs.writeFileSync(env.CONSOLE_CODEX_CONFIG,JSON.stringify({unifiedRecallEnabled:true,agentId:'alice'}))
 fs.writeFileSync(env.CONSOLE_ANTIGRAVITY_CONFIG,JSON.stringify({unifiedRecallEnabled:true,agentId:'alice'}))
 const call=(args,overrides={})=>JSON.parse(execFileSync(host,args,{env:{...env,...overrides},encoding:'utf8',timeout:30000,stdio:['ignore','pipe','pipe']}))
 const codexId='codex-large-native', codexPath=path.join(env.CODEX_HOME,'native.jsonl')
 const h=line({type:'session_meta',payload:{id:codexId,cwd:seed.workspace}})
 const noise=line({type:'response_item',payload:{type:'function_call_output',output:'ZZ-SYNTHETIC-NOISE'.repeat(4096)}}).repeat(80)
 const m=line({type:'response_item',ordinal:1,timestamp:'2026-12-23T00:00:00Z',payload:{type:'message',role:'user',id:'one',content:[{type:'input_text',text:'large synthetic 原话 exact'}]}})
 const codexRaw=Buffer.from(h+noise+m)
 assert.ok(codexRaw.length>5*1024*1024)
 fs.writeFileSync(codexPath,codexRaw)
 const db=new DatabaseSync(path.join(env.CODEX_HOME,'state_5.sqlite'))
 db.exec('CREATE TABLE threads (id TEXT, rollout_path TEXT, cwd TEXT, archived INTEGER, title TEXT, name TEXT, first_user_message TEXT)')
 db.prepare("INSERT INTO threads VALUES (?1,?2,?3,0,'t','t','x')").run(codexId,codexPath,seed.workspace);db.close()
 assert.equal(call(['codex-scan']).scan,'codex')
 let got=await captureStatusV2({host:'codex',sessionId:codexId,sourceId:codexId})
 assert.equal(got.ok,true,JSON.stringify(got));assert.equal(got.data.lastReceipt.snapshotSha256,sha(codexRaw))
 assert.equal(got.data.lastReceipt.scan.newIngested,1)
 const readCursor=()=>JSON.parse(JSON.parse(fs.readFileSync(env.CONSOLE_CODEX_TRANSCRIPT_STATE,'utf8')).sessions[codexId].cursor).byteOffset
 assert.equal(readCursor(),codexRaw.length)
 // Append a partial UTF8 record; service accepts only committed complete prefix,
 // but host refuses a full receipt and must not advance its local source cursor.
 const partial=Buffer.concat([codexRaw,Buffer.from([0xe4,0xb8])]);fs.writeFileSync(codexPath,partial)
 assert.equal(call(['codex-scan']).scan,'codex');assert.equal(readCursor(),codexRaw.length)
 const append=line({type:'response_item',ordinal:2,timestamp:'2026-12-23T00:00:01Z',payload:{type:'message',role:'assistant',id:'two',phase:'final_answer',content:[{type:'output_text',text:'next exact'}]}})
 const full=Buffer.concat([codexRaw,Buffer.from(append)]);fs.writeFileSync(codexPath,full)
 assert.equal(call(['codex-scan']).scan,'codex');assert.equal(readCursor(),full.length)
 got=await captureStatusV2({host:'codex',sessionId:codexId,sourceId:codexId})
 assert.equal(got.data.lastReceipt.snapshotSha256,sha(full));assert.equal(got.data.formalCommittedCursor,2)
 console.log('PASS native Rust Codex collector >5MiB base64, exact bytes, partial cursor no advance, full append')
 // Antigravity actual collector uses same Rust producer.
 const agyId='agy-large-native', brain=path.join(fixture,'brain'), agyDir=path.join(brain,agyId,'.system_generated','logs');fs.mkdirSync(agyDir,{recursive:true})
 const agyRaw=Buffer.from(line({type:'USER_INPUT',source:'USER_EXPLICIT',step_index:1,created_at:'2026-12-23T00:00:00Z',content:'<USER_REQUEST>large AGY 原话</USER_REQUEST>'})+line({type:'TOOL_RESULT',content:'AGY-PRIVATE-NOISE'.repeat(4096)}).repeat(96))
 assert.ok(agyRaw.length>5*1024*1024);fs.writeFileSync(path.join(agyDir,'transcript_full.jsonl'),agyRaw)
 const adb=new DatabaseSync(env.CONSOLE_ANTIGRAVITY_SUMMARIES_DB);adb.exec('CREATE TABLE conversation_summaries (conversation_id TEXT, title TEXT, workspace_uris TEXT, parent_conversation_id TEXT, killed INTEGER)');adb.prepare("INSERT INTO conversation_summaries VALUES (?1,'t',?2,'',0)").run(agyId,seed.workspace);adb.close()
 assert.equal(call(['agy-scan',brain,path.join(fixture,'agy-state.json')]).scan,'agy')
 got=await captureStatusV2({host:'antigravity',sessionId:agyId,sourceId:agyId});assert.equal(got.ok,true,JSON.stringify(got));assert.equal(got.data.lastReceipt.snapshotSha256,sha(agyRaw));assert.equal(got.data.lastReceipt.scan.newIngested,1)
 console.log('PASS native Rust Antigravity collector >5MiB base64 exact bytes')
 // Large actual DSH collector push. Compressed body >1MiB, decoded >8MiB.
 const sid='dsh-large-native',sessionsRoot=path.join(fixture,'sessions'),dir=path.join(sessionsRoot,'ws',sid);fs.mkdirSync(dir,{recursive:true})
 const header=Buffer.from(line({type:'session',version:4,id:sid,cwd:seed.workspace}))
 const msg=line({type:'user/message',seq:1,time:1797970087252,data:{id:'u1',source:{kind:'user'},content:'large synthetic DSH 原话'}})
 const tool=Array.from({length:80},()=>line({type:'tool/result',data:{output:randomBytes(65536).toString('hex')}})).join('')
 const body=Buffer.from(msg+tool), raw=Buffer.concat([zlib.zstdCompressSync(header),zlib.zstdCompressSync(body)])
 assert.ok(body.length>8*1024*1024&&raw.length>1024*1024)
 const file=path.join(dir,'session.v4.jsonl.zstd');fs.writeFileSync(file,raw)
 let requests=0
 const stateFile=path.join(fixture,'dsh-state.json')
 const collector=createTranscriptCollector({agentId:'alice',sessionsRoot,stateFile,archiveDir:path.join(fixture,'archive'),workspaceStorageFile:path.join(fixture,'workspace.json'),fetchImpl:async(url,opts)=>{
   if(String(url).endsWith('/v2/capture/host-snapshot')){requests++;const data=JSON.parse(opts.body);assert.equal(typeof data.snapshotBase64,'string');assert.equal(data.snapshotBytes,undefined);assert.equal(data.snapshotText,undefined);assert.equal(sha(Buffer.from(data.snapshotBase64,'base64')),sha(fs.readFileSync(file)))}
   return fetch(url,opts)
 }})
 await collector.scanOnce()
 got=await captureStatusV2({host:'dsh',sessionId:sid,sourceId:sid});assert.equal(got.ok,true,JSON.stringify(got));assert.equal(got.data.lastReceipt.snapshotSha256,sha(raw));assert.equal(got.data.lastReceipt.scan.newIngested,1);assert.equal(got.data.lastReceipt.decodedBytes,header.length+body.length);assert.equal(requests,1)
 const cursor=()=>JSON.parse(JSON.parse(fs.readFileSync(stateFile,'utf8')).sessions[sid].cursor).byteOffset
 assert.equal(cursor(),raw.length)
 const next=Buffer.concat([raw,zlib.zstdCompressSync(Buffer.from(line({type:'user/message',seq:2,time:1797970087253,data:{id:'u2',source:{kind:'user'},content:'dsh append'}})))])
 fs.writeFileSync(file,next)
 process.env.UC_MEMORY_V2_TOKEN='bad-token';await collector.scanOnce();assert.equal(cursor(),raw.length)
 process.env.UC_MEMORY_V2_TOKEN=token;await collector.scanOnce();assert.equal(cursor(),next.length)
 got=await captureStatusV2({host:'dsh',sessionId:sid,sourceId:sid});assert.equal(got.data.formalCommittedCursor,2);assert.equal(requests,3)
 console.log('PASS actual DSH collector >8MiB decoded >1MiB compressed single base64 POST; 401 no cursor; append retry succeeds')
 const rejected=await captureSnapshotV2({host:'dsh',sessionId:'cap',sourceId:'cap',encoding:'zstd',snapshotBytes:Buffer.alloc(SNAPSHOT_RAW_MAX+1)},()=>{throw Error('oversize must never send')})
 assert.equal(rejected.ok,false)
 const invalid=await captureSnapshotV2({host:'dsh',sessionId:'cap',sourceId:'cap',encoding:'zstd',snapshotBytes:[-1,256]},()=>{throw Error('invalid byte array must never send')})
 assert.equal(invalid.ok,false)
 const capFile=path.join(fixture,'oversize.jsonl');fs.writeFileSync(capFile,Buffer.alloc(SNAPSHOT_RAW_MAX+1))
 assert.equal(call(['codex','cap',seed.workspace,capFile]).ok,false)
 console.log('PASS producer raw cap and invalid byte compatibility input fail closed before transport')
} finally {srv.kill()}
