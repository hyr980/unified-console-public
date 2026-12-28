// Only the selected player's decoded audio. No microphone or desktop input.
if (video.paused || video.ended || video.readyState < 2) return fail("audio-not-playing","请先播放目标视频");
if (video.mediaKeys || !video.captureStream || !window.AudioContext) return fail("audio-unavailable","当前视频不允许读取音轨");
const initialUrl=location.href, initialSrc=video.currentSrc;
const stream=video.captureStream();
let context,source,processor;
try {
  const tracks=stream.getAudioTracks();
  if (tracks.length!==1) return fail("audio-track-missing","没有唯一可用的音轨");
  context=new AudioContext({sampleRate:16000});
  if(context.sampleRate!==16000) return fail("audio-format","不支持 16 kHz 采样");
  source=context.createMediaStreamSource(new MediaStream(tracks));
  processor=context.createScriptProcessor(2048,1,1);
  const samples=new Int16Array(p.seconds*16000);
  let offset=0, energy=0, moved=false;
  const changed=()=>{
    const visible=findPlayers();
    return video.seeking || video.paused || video.ended || !video.isConnected ||
    initialUrl!==location.href || initialSrc!==video.currentSrc || video.currentTime<atSec ||
    visible.length!==1 || visible[0]!==video || tracks[0].readyState!=="live";
  };
  await new Promise(resolve=>{
    const timer=setTimeout(resolve,(p.seconds+2)*1000);
    const finish=()=>{clearTimeout(timer);resolve()};
    processor.onaudioprocess=({inputBuffer})=>{
      if(changed()){moved=true;finish();return}
      const chunk=inputBuffer.getChannelData(0);
      for(let i=0;i<chunk.length&&offset<samples.length;i++){
        const v=Math.max(-1,Math.min(1,chunk[i]));
        energy+=v*v;
        samples[offset++]=Math.round(v*32767);
      }
      if(offset>=samples.length)finish();
    };
    source.connect(processor);
    processor.connect(context.destination);
    context.resume().catch(finish);
  });
  if(moved||changed())return fail("audio-source-changed","播放中断或目标已变化");
  if(offset!==samples.length||energy/offset<1e-8)return fail("audio-empty","音轨静音、跨域受限或读取超时");
  const bytes=new Uint8Array(samples.buffer);
  let binary="";
  for(let i=0;i<bytes.length;i+=8192)binary+=String.fromCharCode(...bytes.subarray(i,i+8192));
  return {ok:true,data:{contentId,atSec,endSec:video.currentTime,pcm:btoa(binary)}};
} finally {
  if(processor){processor.onaudioprocess=null;processor.disconnect()}
  if(source)source.disconnect();
  stream.getTracks().forEach(t=>t.stop());
  if(context)await context.close();
}
