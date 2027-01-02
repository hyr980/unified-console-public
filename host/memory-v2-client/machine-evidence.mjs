import fs from 'node:fs'
import path from 'node:path'
import zlib from 'node:zlib'
import {createHash} from 'node:crypto'
const hash=b=>createHash('sha256').update(b).digest('hex')
const MAX=16*1024*1024, DECODED=64*1024*1024
const validId=s=>typeof s==='string'&&/^[A-Za-z0-9._:-]{4,128}$/.test(s)
const sha=s=>typeof s==='string'&&/^[0-9a-f]{64}$/.test(s)
function fail(){throw Error('machine evidence verification blocked')}
function safePath(p,dir=false){
 if(!p||!path.isAbsolute(p))fail()
 const resolved=path.resolve(p)
 for(let q=resolved;;q=path.dirname(q)){const s=fs.lstatSync(q);if(s.isSymbolicLink())fail();if(path.dirname(q)===q)break}
 const s=fs.lstatSync(resolved);if(dir?!s.isDirectory():!s.isFile())fail()
 return resolved
}
function readBound(p){
 const f=safePath(p);const fd=fs.openSync(f,'r');try{
  const before=fs.fstatSync(fd);if(before.size>MAX)fail()
  const b=Buffer.alloc(before.size);let at=0;while(at<b.length){const n=fs.readSync(fd,b,at,b.length-at,at);if(!n)fail();at+=n}
  const after=fs.fstatSync(fd);if(after.size!==before.size||after.mtimeMs!==before.mtimeMs)fail();return b
 }finally{fs.closeSync(fd)}
}
function parseBound(p){return JSON.parse(new TextDecoder('utf-8',{fatal:true}).decode(readBound(p)))}
function recordRows(decoded,host){
 const rows=[];let at=0,line=0
 for(;;){const end=decoded.indexOf(10,at);if(end<0)break;line++
  const raw=decoded.subarray(at,end),start=at;at=end+1
  if(!raw.length)continue
  const text=new TextDecoder('utf-8',{fatal:true}).decode(raw);if(!text.trim())continue
  const v=JSON.parse(text);let uid
  if(host==='dsh'&&v.type==='user/message'&&Number.isSafeInteger(v.seq))uid='seq:'+v.seq+':id:'+(v.data?.id||'')
  if(host==='codex'&&v.type==='response_item'&&v.payload?.type==='message'&&v.payload?.role==='user')uid='ord:'+(Number.isSafeInteger(v.ordinal)?v.ordinal:start)+':id:'+(v.payload?.id||'')
  if(host==='antigravity'&&v.type==='SYSTEM_MESSAGE'&&Number.isSafeInteger(v.step_index))uid='step:'+v.step_index
  if(uid)rows.push({uid,line,recordSha256:hash(raw),v})
 }
 return rows
}
// Exact zstd frame boundaries, no magic searching inside compressed blocks. The
// authoritative service repeats validation with its native bounded decoder.
function decodeFrames(bytes){
 let at=0,frames=0,total=0;const chunks=[]
 const read=n=>{if(at+n>bytes.length)throw Error('partial-frame');const x=bytes.subarray(at,at+n);at+=n;return x}
 const num=n=>{const b=read(n);let x=0n;for(let i=0;i<b.length;i++)x|=BigInt(b[i])<<BigInt(i*8);return x}
 while(at<bytes.length){
  const start=at;try {
   const magic=Number(num(4));if(++frames>16384)fail()
   if(magic>=0x184d2a50&&magic<=0x184d2a5f){read(Number(num(4)));continue}
   if(magic!==0xfd2fb528)fail()
   const h=Number(num(1));if(h&8)fail()
   const single=!!(h&32),checksum=!!(h&4)
   let window=0n;if(!single){const wd=Number(num(1)),base=1n<<BigInt(10+(wd>>3));window=base+(base/8n)*BigInt(wd&7)}
   if(num([0,1,2,4][h&3])!==0n)fail()
   const fcs=[single?1:0,2,4,8][h>>6];let size=fcs?num(fcs)+(fcs===2?256n:0n):null
   if(single)window=size??0n
   if(window>16777216n||size!==null&&size>BigInt(DECODED-total))fail()
   for(;;){const bh=Number(num(3)),kind=(bh>>1)&3,len=bh>>3
    if(kind===3||BigInt(len)>(window<131072n?window:131072n))fail()
    read(kind===1?1:len);if(bh&1)break
   }
   if(checksum)read(4)
   const remaining=DECODED-total;if(remaining<=0)fail()
   const chunk=zlib.zstdDecompressSync(bytes.subarray(start,at),{maxOutputLength:remaining})
   if(chunk.length>remaining||size!==null&&BigInt(chunk.length)!==size)fail()
   chunks.push(chunk);total+=chunk.length
  }catch(e){if(e.message==='partial-frame'){at=start;break}throw e}
 }
 return Buffer.concat(chunks,total)
}
function same(a,b){return a.uid===b.uid&&a.line===b.line&&a.recordSha256===b.recordSha256&&a.envelope===b.envelope&&a.evidenceRef===b.evidenceRef}
function proof(row,p){
 if(!row||p.uid!==row.uid||p.line!==row.line||p.recordSha256!==row.recordSha256||!sha(p.recordSha256)||typeof p.envelope!=='string'||!p.envelope.trim()||Buffer.byteLength(p.envelope)>16384||typeof p.evidenceRef!=='string'||!p.evidenceRef.trim()||Buffer.byteLength(p.evidenceRef)>256)fail()
 return {uid:p.uid,line:p.line,recordSha256:p.recordSha256,envelope:p.envelope,evidenceRef:p.evidenceRef}
}
function extract(content){return typeof content==='string'?content:Array.isArray(content)?content.map(v=>typeof v==='string'?v:v?.type==='text'&&typeof v.text==='string'?v.text:'').join(''):''}
function fromReceipt(row,receipts,sid){
 const d=row.v.data,src=d?.source,rpc=src?.rpcId
 if(!['user','system'].includes(src?.kind)||typeof rpc!=='string'||!rpc.startsWith('office-v2-'))return null
 const dlv=rpc.slice('office-v2-'.length)
 if(!validId(dlv)||!validId(d.id))return null
 const hits=receipts.filter(x=>x?.key==='dlv:'+dlv)
 if(hits.length!==1)return null
 const val=hits[0].value,r=val?.receipt
 if(val?.sessionId!==sid||r?.sessionId!==sid||val.msgId!==r.msgId||!validId(val.msgId)||val.roomId!==r.roomId||!validId(val.roomId)
   ||r.deliveryId!==dlv||r.officeV2!==true||r.ok!==true||r.accepted!==true||r.deliveryStatus!=='delivered'||r.itemId!==d.id)return null
 const envelope=extract(d.content);if(!envelope.trim()||Buffer.byteLength(envelope)>16384)return null
 return {uid:row.uid,line:row.line,recordSha256:row.recordSha256,envelope,evidenceRef:'dsh-office-v2:'+hash(dlv)+':'+hash(val.msgId)+':'+hash(d.id)}
}
function persist(file,val){
 const bytes=Buffer.from(JSON.stringify(val));if(bytes.length>MAX)fail()
 const tmp=file+'.'+process.pid+'.tmp';let fd
 try{fd=fs.openSync(tmp,'wx',0o600);fs.writeFileSync(fd,bytes);fs.fsyncSync(fd);fs.closeSync(fd);fd=undefined;fs.renameSync(tmp,file)}
 finally{if(fd!==undefined)fs.closeSync(fd);if(fs.existsSync(tmp))fs.unlinkSync(tmp)}
}
const STALE_LOCK_MS=60_000
function pidAlive(pid){
 if(!Number.isInteger(pid)||pid<=0)return false
 try{process.kill(pid,0);return true}catch(e){return e?.code==='EPERM'}
}
function acquireLock(lock){
 const payload=JSON.stringify({pid:process.pid,createdAtMs:Date.now()})
 for(let attempt=0;attempt<2;attempt++){
  try{
   const fd=fs.openSync(lock,'wx',0o600)
   try{fs.writeFileSync(fd,payload);fs.fsyncSync(fd)}catch{}
   return fd
  }catch(e){
   if(e?.code!=='EEXIST'||attempt>0)throw e
   let stale=false
   try{
    const st=fs.lstatSync(lock)
    const raw=fs.readFileSync(lock,'utf8')
    const meta=raw.trim()?JSON.parse(raw):null
    const age=Date.now()-(Number.isFinite(meta?.createdAtMs)?meta.createdAtMs:st.mtimeMs)
    stale=(meta&&Number.isInteger(meta.pid)&&!pidAlive(meta.pid))||age>STALE_LOCK_MS
   }catch{
    try{const st=fs.lstatSync(lock);stale=(Date.now()-st.mtimeMs)>STALE_LOCK_MS}catch{stale=false}
   }
   if(!stale)throw e
   try{fs.unlinkSync(lock)}catch{}
  }
 }
 fail()
}
export function configuredMachineEvidence(input,raw){
 const manifest=process.env.UC_MEMORY_V2_MACHINE_EVIDENCE_FILE,pin=process.env.UC_MEMORY_V2_MACHINE_EVIDENCE_SHA256
 const receipts=process.env.UC_MEMORY_V2_DSH_OFFICE_RECEIPTS_FILE, runtime=process.env.UC_MEMORY_V2_MACHINE_EVIDENCE_RUNTIME_DIR
 if(!manifest&&!pin&&!receipts&&!runtime)return []
 if(Boolean(manifest)!==Boolean(pin)||receipts&&!runtime)fail()
 const host=input.host,sid=String(input.sessionId),sourceId=String(input.sourceId)
 const decoded=input.encoding==='zstd'?decodeFrames(raw):raw
 const rows=recordRows(decoded,host),byLine=new Map(rows.map(r=>[r.line,r]))
 const proofs=new Map(),add=p=>{const v=proof(byLine.get(p.line),p);if(proofs.has(v.line)&&!same(proofs.get(v.line),v))fail();proofs.set(v.line,v)}
 if(manifest){
  const exact=readBound(manifest);if(!sha(pin)||hash(exact)!==pin)fail()
  const doc=JSON.parse(new TextDecoder('utf8',{fatal:true}).decode(exact))
  if(doc.schemaVersion!==1||!Array.isArray(doc.sessions))fail()
  const hits=doc.sessions.filter(s=>s.host===host&&s.sessionId===sid&&s.sourceId===sourceId)
  if(hits.length>1||hits[0]&&!Array.isArray(hits[0].records))fail()
  for(const p of hits[0]?.records||[])add(p)
 }
 if(runtime&&host==='dsh'){
  const dir=safePath(runtime,true),file=path.join(dir,hash(host+'\0'+sid+'\0'+sourceId)+'.json'),lock=file+'.lock'
  const fd=acquireLock(lock)
  try {
   let state={schemaVersion:1,host,sessionId:sid,sourceId,records:[],gaps:[]}
   if(fs.existsSync(file))state=parseBound(file)
   if(state.schemaVersion!==1||state.host!==host||state.sessionId!==sid||state.sourceId!==sourceId||!Array.isArray(state.records)||!Array.isArray(state.gaps))fail()
   for(const p of state.records)add(p)
   let entries=[]
   if(receipts){const doc=parseBound(receipts);if(doc.version!==1||!Array.isArray(doc.entries))fail();entries=doc.entries}
   const next=[]
   const gaps=new Map(state.gaps.map(g=>[g.uid+'\0'+g.recordSha256,g]))
   for(const row of rows){
    const rpc=row.v.data?.source?.rpcId
    if(typeof rpc!=='string'||!(rpc.startsWith('console-wake-')||rpc.startsWith('office-v2-')))continue
    if(proofs.has(row.line)){gaps.delete(row.uid+'\0'+row.recordSha256);continue}
    const p=fromReceipt(row,entries,sid)
    if(p){
     // A previously skipped unknown record cannot safely become proof on
     // append-only replay; require separate operator reconciliation.
     if(gaps.has(row.uid+'\0'+row.recordSha256))fail()
     add(p);next.push(p)
    }else gaps.set(row.uid+'\0'+row.recordSha256,{uid:row.uid,line:row.line,recordSha256:row.recordSha256,reason:'native-office-rpc-without-unique-delivery-proof'})
   }
   state.records.push(...next);state.gaps=[...gaps.values()]
   if(state.records.length>4096||state.gaps.length>16384)fail()
   persist(file,state)
  }finally{
   try{fs.closeSync(fd)}catch{}
   try{fs.unlinkSync(lock)}catch{}
  }
 }
 if(proofs.size>4096)fail()
 return [...proofs.values()].sort((a,b)=>a.line-b.line).map(({line,recordSha256,envelope,evidenceRef})=>({line,recordSha256,envelope,evidenceRef}))
}
