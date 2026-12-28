// Capture a short native video/audio clip from the currently playing <video> element only.
// No microphone, no screen capture, no stream URL extraction, respects DRM (mediaKeys).
if (video.paused || video.ended || video.readyState < 2) return fail("clip-not-playing", "请先播放目标视频");
if (video.mediaKeys || !video.captureStream || typeof MediaRecorder === "undefined")
  return fail("clip-unavailable", "当前视频或浏览器不支持原生片段捕获");
const initialUrl = location.href, initialSrc = video.currentSrc;
const rawStream = video.captureStream();
let stream = rawStream, recorder;
try {
  const vTracks = rawStream.getVideoTracks();
  const aTracks = rawStream.getAudioTracks();
  if (p.audioOnly) {
    if (!aTracks.length) return fail("clip-audio-missing", "当前视频没有可用音轨");
    stream = new MediaStream(aTracks);
  } else {
    if (!vTracks.length && !aTracks.length) return fail("clip-track-missing", "当前视频没有可用音画轨道");
  }
  const candidates = p.audioOnly
    ? ["audio/webm;codecs=opus", "audio/webm"]
    : ["video/webm;codecs=vp8,opus", "video/webm;codecs=vp9,opus", "video/webm", "audio/webm;codecs=opus", "audio/webm"];
  const chosen = candidates.find(m => MediaRecorder.isTypeSupported(m)) || "";
  if (!chosen) return fail("clip-codec-unsupported", "浏览器不支持 WebM 录制编码");
  const opts = { mimeType: chosen, audioBitsPerSecond: 64000 };
  if (chosen.startsWith("video/")) opts.videoBitsPerSecond = 550000;
  recorder = new MediaRecorder(stream, opts);
  const chunks = [];
  let moved = false;
  const changed = () => {
    const visible = findPlayers();
    return video.seeking || video.paused || video.ended || !video.isConnected ||
      initialUrl !== location.href || initialSrc !== video.currentSrc ||
      visible.length !== 1 || visible[0] !== video;
  };
  await new Promise((resolve) => {
    let finished = false;
    const finish = () => {
      if (finished) return;
      finished = true;
      clearInterval(watchTimer);
      clearTimeout(stopTimer);
      clearTimeout(hardTimer);
      resolve();
    };
    recorder.ondataavailable = (ev) => { if (ev.data && ev.data.size > 0) chunks.push(ev.data); };
    recorder.onerror = finish;
    recorder.onstop = finish;
    const watchTimer = setInterval(() => {
      if (changed()) {
        moved = true;
        if (recorder.state === "recording") { try { recorder.stop(); } catch (_) { finish(); } }
        else finish();
      }
    }, 250);
    const stopTimer = setTimeout(() => {
      if (recorder.state === "recording") { try { recorder.stop(); } catch (_) { finish(); } }
      else finish();
    }, p.seconds * 1000);
    const hardTimer = setTimeout(finish, (p.seconds + 3) * 1000);
    recorder.start(500);
  });
  if (moved) return fail("clip-source-changed", "播放中断或目标视频已变化");
  const baseMime = chosen.split(";")[0];
  const blob = new Blob(chunks, { type: baseMime });
  if (!blob.size || blob.size < 256) return fail("clip-empty", "录制的视频片段为空（可能跨域受限或尚未起播）");
  if (blob.size > 7 * 1024 * 1024) return fail("clip-too-large", "片段超过 7 MB 传输上限，请缩短 seconds");
  const buf = new Uint8Array(await blob.arrayBuffer());
  let binary = "";
  for (let i = 0; i < buf.length; i += 8192) {
    binary += String.fromCharCode(...buf.subarray(i, i + 8192));
  }
  return {
    ok: true,
    data: {
      contentId,
      atSec,
      endSec: video.currentTime,
      mimeType: baseMime,
      bytes: buf.length,
      dataBase64: btoa(binary),
    },
  };
} finally {
  if (recorder && recorder.state === "recording") { try { recorder.stop(); } catch (_) {} }
  rawStream.getTracks().forEach(t => t.stop());
}
