// Stitch already-captured watch frames (base64 PNGs) into one timestamped contact sheet PNG.
try {
  const frames = Array.isArray(p.frames) ? p.frames : [];
  if (!frames.length) return { ok: false, code: "frame-missing", missing_reason: "没有可拼接的帧" };
  const fmtTime = (sec) => {
    const s = Math.max(0, Math.floor(Number.isFinite(sec) ? sec : 0));
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    const r = s % 60;
    const mm = String(m).padStart(2, "0");
    const ss = String(r).padStart(2, "0");
    return h > 0 ? `${h}:${mm}:${ss}` : `${mm}:${ss}`;
  };
  const loadImg = (b64) => new Promise((resolve, reject) => {
    const img = new Image();
    img.onload = () => resolve(img);
    img.onerror = () => reject(new Error("decode-failed"));
    img.src = "data:image/png;base64," + b64;
  });
  const loaded = [];
  for (const f of frames) {
    const img = await loadImg(f.dataBase64);
    loaded.push({
      index: Number(f.index) || (loaded.length + 1),
      atSec: Number(f.atSec) || 0,
      label: fmtTime(Number(f.atSec) || 0),
      img,
    });
  }
  const srcW = loaded[0].img.naturalWidth || 480;
  const srcH = loaded[0].img.naturalHeight || 270;
  const aspect = srcW / srcH;
  const count = loaded.length;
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
  const maxDim = Math.min(Math.max(Number(p.maxWidth) || 1280, 480), 1600);
  const maxH = Math.round(maxDim * 1.25);
  const gap = 4;
  const headerH = 26;
  const rawCellW = Math.min(srcW, Math.floor((maxDim - gap * (bestCols + 1)) / bestCols));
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
    if (!ctx) return { ok: false, code: "frame-unavailable", missing_reason: "浏览器无法创建拼图画布" };
    ctx.fillStyle = "#111216";
    ctx.fillRect(0, 0, w, h);
    ctx.fillStyle = "#181a20";
    ctx.fillRect(0, 0, w, headerH);
    const title = `${String(p.contentId || "")}  ·  ${count} segments (${bestCols}x${bestRows})  ·  ${loaded[0].label} - ${loaded[loaded.length - 1].label}`;
    ctx.font = "600 12px system-ui, -apple-system, Segoe UI, sans-serif";
    ctx.fillStyle = "#e8eaef";
    ctx.textBaseline = "middle";
    ctx.fillText(title, 10, headerH / 2 + 0.5, w - 20);
    const fontPx = Math.max(11, Math.min(14, Math.round(cellW / 20)));
    for (let i = 0; i < loaded.length; i++) {
      const item = loaded[i];
      const col = i % bestCols;
      const row = Math.floor(i / bestCols);
      const x = gap + col * (cellW + gap);
      const y = headerH + gap + row * (cellH + gap);
      ctx.drawImage(item.img, x, y, cellW, cellH);
      drawPill(ctx, x + 6, y + 6, `#${item.index} ${item.label}`, fontPx);
    }
    const png = outCanvas.toDataURL("image/png");
    if (!png.startsWith(prefix) || png.length === prefix.length)
      return { ok: false, code: "frame-unavailable", missing_reason: "浏览器未返回拼图 PNG" };
    if (png.length - prefix.length <= 3.5 * 1024 * 1024) {
      return {
        ok: true,
        data: {
          cols: bestCols,
          rows: bestRows,
          width: w,
          height: h,
          mimeType: "image/png",
          dataBase64: png.slice(prefix.length),
        },
      };
    }
    scale *= 0.8;
  }
  return { ok: false, code: "frame-too-large", missing_reason: "拼图超过传输上限" };
} catch (e) {
  return { ok: false, code: "stitch-failed", missing_reason: String(e && e.message || e) };
}
