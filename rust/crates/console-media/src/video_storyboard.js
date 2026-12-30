// Capture a single composite storyboard grid with timestamps directly from the active <video>.
// Works identically on Bilibili (landscape/portrait) and Douyin (portrait/landscape), no stream download.
if (video.mediaKeys) return fail("frame-protected", "受保护的视频不能生成故事板");
if (video.readyState < 2 || !video.videoWidth || !video.videoHeight)
  return fail("frame-missing", "播放器还没有可读取的画面");
const dur = video.duration;
if (!Number.isFinite(dur) || dur <= 0)
  return fail("video-not-ready", "播放器尚未给出有效时长");

const hasStart = typeof p.startSec === "number" && Number.isFinite(p.startSec);
const hasEnd = typeof p.endSec === "number" && Number.isFinite(p.endSec);
const margin = (!hasStart && !hasEnd && dur > 6) ? Math.min(dur * 0.02, 5) : 0;
let rangeStart = hasStart ? Math.min(Math.max(p.startSec, 0), dur) : margin;
let rangeEnd = hasEnd ? Math.min(Math.max(p.endSec, 0), dur) : Math.max(rangeStart, dur - margin);
if (video.seekable && video.seekable.length > 0) {
  const seekMax = video.seekable.end(video.seekable.length - 1);
  if (rangeStart > seekMax + 0.5)
    return fail("seek-out-of-range", "起始时刻超出可播放区间");
  if (!hasEnd && rangeEnd > seekMax) rangeEnd = Math.max(rangeStart, seekMax);
}
if (hasStart && hasEnd && rangeEnd <= rangeStart)
  return fail("bad-args", "endSec 必须大于 startSec 且在视频时长内");

const reqFrames = Math.min(Math.max(Math.round(Number(p.frames) || 9), 4), 16);
const targets = [];
if (rangeEnd - rangeStart < 0.2) {
  targets.push(Math.round(rangeStart * 1000) / 1000);
} else {
  for (let i = 0; i < reqFrames; i++) {
    const t = rangeStart + ((rangeEnd - rangeStart) * i) / (reqFrames - 1);
    targets.push(Math.round(t * 1000) / 1000);
  }
}

const fmtTime = (sec) => {
  const s = Math.max(0, Math.floor(Number.isFinite(sec) ? sec : 0));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const r = s % 60;
  const mm = String(m).padStart(2, "0");
  const ss = String(r).padStart(2, "0");
  return h > 0 ? `${h}:${mm}:${ss}` : `${mm}:${ss}`;
};

const waitSeek = async (target) => {
  if (Math.abs(video.currentTime - target) < 0.08 && video.readyState >= 2) return true;
  const ok = await new Promise((resolve) => {
    let done = false;
    const finish = (v) => {
      if (done) return;
      done = true;
      video.removeEventListener("seeked", onOk);
      video.removeEventListener("error", onErr);
      clearTimeout(timer);
      resolve(v);
    };
    const onOk = () => finish(true);
    const onErr = () => finish(false);
    const timer = setTimeout(() => finish(false), 2400);
    video.addEventListener("seeked", onOk, { once: true });
    video.addEventListener("error", onErr, { once: true });
    try { video.currentTime = target; } catch (_) { finish(false); }
  });
  if (!ok) return false;
  // Background WebViews throttle requestAnimationFrame; use a short fixed settle delay.
  await new Promise((r) => setTimeout(r, 45));
  return video.readyState >= 2;
};

const initialUrl = location.href;
const initialSrc = video.currentSrc;
const origTime = video.currentTime;
const origPaused = video.paused;
const srcW = video.videoWidth;
const srcH = video.videoHeight;
const aspect = srcW / srcH;
const tileCapW = Math.min(srcW, aspect >= 1 ? 560 : 360);
const tileCapH = Math.max(1, Math.round(tileCapW / aspect));
const startedAt = Date.now();
const captured = [];
let partial = false;

try {
  if (!origPaused) {
    try { video.pause(); } catch (_) {}
  }
  for (let i = 0; i < targets.length; i++) {
    if (Date.now() - startedAt > 22000) {
      partial = true;
      break;
    }
    if (location.href !== initialUrl || video.currentSrc !== initialSrc || !video.isConnected || video.error) {
      partial = true;
      break;
    }
    const targetSec = targets[i];
    const settled = await waitSeek(targetSec);
    if (!settled) {
      partial = true;
      continue;
    }
    const tile = document.createElement("canvas");
    tile.width = tileCapW;
    tile.height = tileCapH;
    const tctx = tile.getContext("2d");
    if (!tctx) return fail("frame-unavailable", "浏览器无法创建画布");
    tctx.drawImage(video, 0, 0, tileCapW, tileCapH);
    if (captured.length === 0) {
      // Probe cross-origin taint on the first tile so SecurityError fails fast.
      tctx.getImageData(0, 0, 1, 1);
    }
    const actualSec = Math.round((Number.isFinite(video.currentTime) ? video.currentTime : targetSec) * 1000) / 1000;
    captured.push({
      index: captured.length + 1,
      requestedSec: targetSec,
      atSec: actualSec,
      label: fmtTime(actualSec),
      canvas: tile,
    });
  }
} finally {
  if (location.href === initialUrl && video.currentSrc === initialSrc && video.isConnected && !video.error) {
    try { video.currentTime = origTime; } catch (_) {}
    if (!origPaused) {
      try {
        const pr = video.play();
        if (pr && typeof pr.catch === "function") pr.catch(() => {});
      } catch (_) {}
    }
  }
}

if (!captured.length)
  return fail("frame-missing", "未能采样到任何有效视频帧");

// Adaptive grid layout: keeps both landscape (Bilibili 16:9) and portrait (Douyin 9:16) uncropped & balanced.
const count = captured.length;
let bestCols = 1;
let bestRows = count;
let bestScore = Infinity;
for (let c = 1; c <= count; c++) {
  const r = Math.ceil(count / c);
  const gridAspect = (c * aspect) / r;
  const emptyRatio = (c * r - count) / (c * r);
  const score = Math.abs(Math.log(gridAspect / 1.35)) + emptyRatio * 0.35;
  if (score < bestScore) {
    bestScore = score;
    bestCols = c;
    bestRows = r;
  }
}

const maxDim = Math.min(Math.max(Number(p.maxWidth) || 1280, 640), 1600);
const maxH = Math.round(maxDim * 1.25);
const gap = 4;
const headerH = 28;
const rawCellW = Math.floor((maxDim - gap * (bestCols + 1)) / bestCols);
const rawCellH = Math.max(1, Math.round(rawCellW / aspect));
const totalRawH = headerH + gap * (bestRows + 1) + rawCellH * bestRows;
let scale = totalRawH > maxH ? (maxH - headerH - gap * (bestRows + 1)) / (rawCellH * bestRows) : 1;
scale = Math.min(1, Math.max(0.25, scale));

const drawPill = (ctx, x, y, text, fontPx) => {
  ctx.font = `600 ${fontPx}px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace`;
  const padX = Math.max(5, Math.round(fontPx * 0.45));
  const padY = Math.max(3, Math.round(fontPx * 0.25));
  const tw = Math.ceil(ctx.measureText(text).width);
  const bw = tw + padX * 2;
  const bh = fontPx + padY * 2;
  const rad = Math.min(6, Math.floor(bh / 3));
  ctx.fillStyle = "rgba(10, 12, 16, 0.78)";
  ctx.beginPath();
  ctx.moveTo(x + rad, y);
  ctx.lineTo(x + bw - rad, y);
  ctx.quadraticCurveTo(x + bw, y, x + bw, y + rad);
  ctx.lineTo(x + bw, y + bh - rad);
  ctx.quadraticCurveTo(x + bw, y + bh, x + bw - rad, y + bh);
  ctx.lineTo(x + rad, y + bh);
  ctx.quadraticCurveTo(x, y + bh, x, y + bh - rad);
  ctx.lineTo(x, y + rad);
  ctx.quadraticCurveTo(x, y, x + rad, y);
  ctx.closePath();
  ctx.fill();
  ctx.strokeStyle = "rgba(255, 255, 255, 0.22)";
  ctx.lineWidth = 1;
  ctx.stroke();
  ctx.fillStyle = "#ffffff";
  ctx.textBaseline = "middle";
  ctx.fillText(text, x + padX, y + bh / 2 + 0.5);
};

const outCanvas = document.createElement("canvas");
const prefix = "data:image/png;base64,";
for (let attempt = 0; attempt < 4; attempt++) {
  const cellW = Math.max(80, Math.round(rawCellW * scale));
  const cellH = Math.max(60, Math.round(cellW / aspect));
  const w = gap * (bestCols + 1) + cellW * bestCols;
  const h = headerH + gap * (bestRows + 1) + cellH * bestRows;
  outCanvas.width = w;
  outCanvas.height = h;
  const ctx = outCanvas.getContext("2d");
  if (!ctx) return fail("frame-unavailable", "浏览器无法创建故事板画布");

  ctx.fillStyle = "#111216";
  ctx.fillRect(0, 0, w, h);
  ctx.fillStyle = "#181a20";
  ctx.fillRect(0, 0, w, headerH);

  const firstLabel = captured[0].label;
  const lastLabel = captured[captured.length - 1].label;
  const titleText = `${contentId}  ·  ${count} frames (${bestCols}x${bestRows})  ·  ${firstLabel} - ${lastLabel} / ${fmtTime(dur)}${partial ? "  [partial]" : ""}`;
  ctx.font = "600 13px system-ui, -apple-system, Segoe UI, sans-serif";
  ctx.fillStyle = "#e8eaef";
  ctx.textBaseline = "middle";
  ctx.fillText(titleText, 10, headerH / 2 + 0.5, w - 20);

  const fontPx = Math.max(11, Math.min(15, Math.round(cellW / 20)));
  for (let i = 0; i < captured.length; i++) {
    const item = captured[i];
    const col = i % bestCols;
    const row = Math.floor(i / bestCols);
    const x = gap + col * (cellW + gap);
    const y = headerH + gap + row * (cellH + gap);
    ctx.drawImage(item.canvas, x, y, cellW, cellH);
    drawPill(ctx, x + 6, y + 6, `#${item.index} ${item.label}`, fontPx);
  }

  const png = outCanvas.toDataURL("image/png");
  if (!png.startsWith(prefix) || png.length === prefix.length)
    return fail("frame-unavailable", "浏览器未返回故事板 PNG");
  if (png.length - prefix.length <= 3.5 * 1024 * 1024) {
    return {
      ok: true,
      partial,
      data: {
        contentId,
        durationSec: Math.round(dur * 1000) / 1000,
        rangeStartSec: Math.round(rangeStart * 1000) / 1000,
        rangeEndSec: Math.round(rangeEnd * 1000) / 1000,
        cols: bestCols,
        rows: bestRows,
        width: w,
        height: h,
        frameCount: count,
        frames: captured.map(({ index, requestedSec, atSec: frameAt, label }) => ({
          index,
          requestedSec,
          atSec: frameAt,
          label,
        })),
        mimeType: "image/png",
        dataBase64: png.slice(prefix.length),
      },
    };
  }
  scale *= 0.8;
}
return fail("frame-too-large", "故事板缩小后仍超过传输上限，请减少 frames 或调小 maxWidth");
