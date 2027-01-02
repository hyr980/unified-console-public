import { createHash } from 'node:crypto'
import { isStringDisplayId, nativeHandoverOperationV2 as callNative } from '../../memory-v2-client/memory-v2-host-client.mjs'

export function writtenHandoverId(result) {
  if (!result || result.isError===true || result.error) return null
  let direct=result.structuredContent
  // DSH may preserve MCP structuredContent or its single JSON text result.
  if (!direct && Array.isArray(result.content) && result.content.length===1 && result.content[0]?.type==='text') {
    try { direct=JSON.parse(result.content[0].text) } catch {return null}
  }
  return direct?.ok===true && direct.dryRun!==true && direct.mode!=='dry-run'
      && isStringDisplayId(direct.id) && direct.id.startsWith('HO-') ? direct.id : null
}

export async function runNativeHandover({member,purpose,workspace,oldSession,trigger,id,create,prompt,register,invoke=callNative}) {
  if (!id?.startsWith('HO-') || !isStringDisplayId(id) || ![member,purpose,workspace,oldSession,trigger].every(v=>typeof v==='string'&&v.length))
    return {ok:false,code:'native-handover-identity-missing'}
  const sourceIdentity=createHash('sha256').update(JSON.stringify(['dsh',member,purpose,workspace,oldSession,trigger,id])).digest('hex')
  const transitionId='uc-ho-'+sourceIdentity, protocolTag='dsh-native-handover-v2'
  const op=(name,args)=>invoke(name,args,workspace)
  const good=r=>r?.httpStatus===200&&r.ok===true
  const fail=async reason=>{await op('handover_auto_fail',{transitionId,reason})}
  const prior=await op('handover_auto_get',{transitionId})
  if (good(prior)) return {ok:false,code:'native-handover-prior-transition',state:prior.state}
  if (prior?.httpStatus!==404)return {ok:false,code:'native-handover-unavailable'}
  const begin=await op('handover_auto_begin',{transitionId,purpose,workspace,id,capabilities:{supportsAutoSessionSwitch:true,supportsDirectBodyDelivery:true,supportsDeliveryAck:true,protocolTag,sourceIdentity}})
  const t=begin?.transition
  if (!good(begin) || t?.transitionId!==transitionId || t.host!=='dsh' || t.member!==member || t.purpose!==purpose || t.oldSessionId!==oldSession || t.id!==id || t.protocolTag!==protocolTag || t.sourceIdentity!==sourceIdentity || t.state!=='pending_dispatch' || t.redacted!==false || !Number.isSafeInteger(t.versionNo) || t.versionNo<1 || typeof t.body!=='string' || !t.body)
    return {ok:false,code:'native-handover-begin-rejected'}
  let newSession
  try {
    newSession=await create()
    if (typeof newSession!=='string' || !newSession || newSession===oldSession)throw new Error('invalid session')
    const message=`[UC automatic handover v2 ${transitionId} ${id} v${t.versionNo}]\n${t.body}`
    const receipt=await prompt(newSession,message,transitionId)
    if (receipt?.accepted!==true || (receipt.sessionId && receipt.sessionId!==newSession))
      throw new Error('native prompt not accepted')
    const disp=await op('handover_auto_dispatch',{transitionId,newSessionId:newSession})
    if (!good(disp)||disp.state!=='dispatched'||disp.newSessionId!==newSession)throw new Error('native dispatch unconfirmed')
    // A queued/accepted promise or mere session creation is not an acknowledgement.
    if (receipt.userMessageWritten!==true || typeof receipt.itemId!=='string' || !receipt.itemId.trim())
      throw new Error('native durable item receipt unavailable')
    if (!(await register(newSession))) throw new Error('native session registration unavailable')
    const ack={transitionId,newSessionId:newSession,id,versionNo:t.versionNo,protocolTag,sourceIdentity}
    const valid=r=>good(r)&&r.state==='rebound'&&r.transitionId===transitionId&&r.newSessionId===newSession
    const confirmed=await op('handover_auto_confirm',ack)
    if (!valid(confirmed) && !valid(await op('handover_auto_get',{transitionId})))
      throw new Error('native confirmation unverified')
    return {ok:true,sessionId:newSession,transitionId,receiptItemId:receipt.itemId}
  } catch {
    await fail('DSH native creation, delivery or receipt failed')
    return {ok:false,code:'native-handover-unconfirmed',...(newSession?{sessionId:newSession}:{})}
  }
}
