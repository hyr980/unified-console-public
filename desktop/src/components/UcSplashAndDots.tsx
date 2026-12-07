import { useEffect, useRef } from 'react';

interface UcSplashAndDotsProps {
  /** 0..1 backend startup progress; reaching 1 triggers UC folding & entrance */
  bootProgress: number;
  /** Incrementing key to replay splash animation cleanly */
  replayKey: number;
  /** Called when cards should begin springing in from nearest window edges */
  onWorkspaceEnter: () => void;
  /** Called when animated UC lands in top-left nav slot */
  onLogoLanded: () => void;
}

export function UcLogoMark({ width = 42, height = 24 }: { width?: number; height?: number }) {
  return (
    <svg width={width} height={height} viewBox="0 0 142 84" fill="none" xmlns="http://www.w3.org/2000/svg">
      <path
        d="M6 6 L6 58 A20 20 0 0 0 26 78 L40 78 A20 20 0 0 0 60 58 L60 6"
        stroke="var(--accent-white)"
        strokeWidth="8.5"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <path
        d="M136 6 L102 6 A20 20 0 0 0 82 26 L82 58 A20 20 0 0 0 102 78 L136 78"
        stroke="var(--accent-white)"
        strokeWidth="8.5"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

export function UcSplashAndDots({
  bootProgress,
  replayKey,
  onWorkspaceEnter,
  onLogoLanded,
}: UcSplashAndDotsProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const pathURef = useRef<SVGPathElement | null>(null);
  const pathCRef = useRef<SVGPathElement | null>(null);
  const groupRef = useRef<SVGGElement | null>(null);
  const progressRef = useRef(bootProgress);
  const onEnterRef = useRef(onWorkspaceEnter);
  const onLandedRef = useRef(onLogoLanded);

  progressRef.current = bootProgress;
  onEnterRef.current = onWorkspaceEnter;
  onLandedRef.current = onLogoLanded;

  useEffect(() => {
    const canvas = canvasRef.current;
    const pathU = pathURef.current;
    const pathC = pathCRef.current;
    const ucGroup = groupRef.current;
    if (!canvas || !pathU || !pathC || !ucGroup) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const GRID_SPACING = 22;
    const RIPPLE_DURATION = 960;
    const RIPPLE_BAND = 115;

    const LETTER_W = 54;
    const LETTER_H = 72;
    const LETTER_GAP = 22;
    const CORNER_R = 20;
    const TOTAL_W = LETTER_W * 2 + LETTER_GAP;

    const FOLD_DURATION = 520;
    const POP_DURATION = 310;
    const FLY_DELAY = 160;
    const FLY_DURATION = 480;
    const CARDS_OFFSET = 160;

    let W = window.innerWidth;
    let H = window.innerHeight;
    let geom = {
      cx: W / 2,
      cy: H / 2,
      uLead: 0,
      uTotal: 1,
      cLead: 0,
      cTotal: 1,
      dx: 0,
      dy: 0,
      targetScale: 0.3,
      maxRadius: 1000,
    };

    const mouse = { x: -9999, y: -9999, sx: -9999, sy: -9999, strength: 0, active: false };
    const onPointerMove = (e: PointerEvent) => {
      mouse.x = e.clientX;
      mouse.y = e.clientY;
      if (!mouse.active) {
        mouse.sx = e.clientX;
        mouse.sy = e.clientY;
      }
      mouse.active = true;
    };
    const onPointerLeave = () => {
      mouse.active = false;
    };
    window.addEventListener('pointermove', onPointerMove);
    window.addEventListener('pointerleave', onPointerLeave);
    window.addEventListener('blur', onPointerLeave);

    function computeGeometry() {
      W = window.innerWidth;
      H = window.innerHeight;
      canvas!.width = Math.floor(W * dpr);
      canvas!.height = Math.floor(H * dpr);
      ctx!.setTransform(dpr, 0, 0, dpr, 0, 0);

      const cx = W / 2;
      const cy = H / 2;
      const topY = cy - LETTER_H / 2;
      const botY = cy + LETTER_H / 2;

      const uL = cx - TOTAL_W / 2;
      const uR = uL + LETTER_W;
      const cL = uR + LETTER_GAP;
      const cR = cL + LETTER_W;
      const R = CORNER_R;

      const dU = `M 0 ${topY} L ${uL} ${topY} L ${uL} ${botY - R} A ${R} ${R} 0 0 0 ${uL + R} ${botY} L ${uR - R} ${botY} A ${R} ${R} 0 0 0 ${uR} ${botY - R} L ${uR} ${topY}`;
      const dC = `M ${W} ${topY} L ${cL + R} ${topY} A ${R} ${R} 0 0 0 ${cL} ${topY + R} L ${cL} ${botY - R} A ${R} ${R} 0 0 0 ${cL + R} ${botY} L ${cR} ${botY}`;

      pathU!.setAttribute('d', dU);
      pathC!.setAttribute('d', dC);

      const targetCenterX = 16 + 12 + 10 + 21;
      const targetCenterY = 16 + 16 + 4 + 12;

      geom = {
        cx,
        cy,
        uLead: uL,
        uTotal: pathU!.getTotalLength(),
        cLead: W - cR,
        cTotal: pathC!.getTotalLength(),
        dx: targetCenterX - cx,
        dy: targetCenterY - cy,
        targetScale: 42 / (TOTAL_W + 12),
        maxRadius: Math.hypot(cx, cy) + RIPPLE_BAND,
      };
    }

    const clamp01 = (v: number) => Math.max(0, Math.min(1, v));
    const easeOutCubic = (t: number) => 1 - Math.pow(1 - t, 3);
    const easeInOutCubic = (t: number) => (t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2);
    const easeOutQuint = (t: number) => 1 - Math.pow(1 - t, 5);

    function setPathWindow(el: SVGPathElement, startDist: number, endDist: number, totalLen: number) {
      const visibleLen = Math.max(0, endDist - startDist);
      el.style.strokeDasharray = `${visibleLen} ${totalLen + 100}`;
      el.style.strokeDashoffset = `${-startDist}`;
    }

    computeGeometry();

    let phase: 'loading' | 'folding' | 'pop' | 'fly' | 'done' = 'loading';
    let phaseStart = performance.now();
    let smoothProgress = 0;
    let rippleActive = false;
    let rippleStartTime = 0;
    let rippleDone = false;
    let cardsTriggered = false;
    let cornerSwapped = false;
    let lastFrame = performance.now();
    let rafId = 0;

    ucGroup.style.opacity = '1';
    ucGroup.style.transform = 'none';
    setPathWindow(pathU, 0, 0, geom.uTotal);
    setPathWindow(pathC, 0, 0, geom.cTotal);

    const onResize = () => {
      computeGeometry();
      if (cornerSwapped) {
        ucGroup.style.opacity = '0';
      }
    };
    window.addEventListener('resize', onResize);

    function renderDots(now: number) {
      ctx!.clearRect(0, 0, W, H);
      if (!rippleActive && !rippleDone) return;

      const rippleT = rippleDone ? 1 : clamp01((now - rippleStartTime) / RIPPLE_DURATION);
      const currentR = easeOutCubic(rippleT) * geom.maxRadius;
      if (rippleT >= 1) rippleDone = true;

      const cols = Math.ceil(W / GRID_SPACING);
      const rows = Math.ceil(H / GRID_SPACING);
      const offsetX = (W - (cols - 1) * GRID_SPACING) / 2;
      const offsetY = (H - (rows - 1) * GRID_SPACING) / 2;

      const geminiStops: ReadonlyArray<[number, number, number]> = [
        [66, 133, 244],  // Gemini Blue
        [155, 114, 203], // Gemini Violet
        [217, 101, 112], // Gemini Coral Rose
        [78, 196, 184],  // Gemini Soft Teal
      ];
      const angleDrift = now * 0.00028;

      const isLight = document.documentElement.dataset.theme === 'light';
      const baseR = isLight ? 15 : 255;
      const baseG = isLight ? 23 : 255;
      const baseB = isLight ? 42 : 255;
      const baseAlpha = isLight ? 0.11 : 0.14;

      for (let r = 0; r < rows; r++) {
        const y = offsetY + r * GRID_SPACING;
        for (let c = 0; c < cols; c++) {
          const x = offsetX + c * GRID_SPACING;
          const distFromCenter = Math.hypot(x - geom.cx, y - geom.cy);

          if (!rippleDone && distFromCenter > currentR) continue;

          let radius = 1.15;
          let alpha = baseAlpha;
          let pointerMix = 0;
          let rgbR = baseR;
          let rgbG = baseG;
          let rgbB = baseB;

          if (!rippleDone) {
            const behindWave = currentR - distFromCenter;
            if (behindWave < RIPPLE_BAND) {
              const u = behindWave / RIPPLE_BAND;
              const swell = Math.pow(Math.sin(u * Math.PI), 1.35);
              radius = 1.15 + swell * 2.55;
              alpha = baseAlpha + swell * (isLight ? 0.34 : 0.56);
            }
          }

          // Smooth magnetic pointer-following dot scale & Gemini 4-color nebula gradient (never washes out white text)
          if (mouse.strength > 0.005 && (rippleDone || rippleT > 0.55)) {
            const dx = x - mouse.sx;
            const dy = y - mouse.sy;
            const md = Math.hypot(dx, dy);
            const influenceR = 220;
            if (md < influenceR) {
              const norm = 1 - md / influenceR;
              const curve = norm * norm * (3 - 2 * norm) * mouse.strength; // smoothstep
              radius = Math.max(radius, 1.1 + curve * 2.25);
              alpha = Math.min(0.52, alpha + curve * 0.36);
              pointerMix = Math.min(1, curve * 1.15);

              // Sample flowing 4-stop Gemini gradient around cursor angle
              let t = ((Math.atan2(dy, dx) + Math.PI) / (Math.PI * 2) + angleDrift) % 1;
              if (t < 0) t += 1;
              const scaled = t * 4;
              const idx0 = Math.floor(scaled) % 4;
              const idx1 = (idx0 + 1) % 4;
              const frac = scaled - Math.floor(scaled);
              const c0 = geminiStops[idx0];
              const c1 = geminiStops[idx1];
              const gr = c0[0] + (c1[0] - c0[0]) * frac;
              const gg = c0[1] + (c1[1] - c0[1]) * frac;
              const gb = c0[2] + (c1[2] - c0[2]) * frac;

              const mixBaseR = isLight ? 30 : 230;
              const mixBaseG = isLight ? 41 : 234;
              const mixBaseB = isLight ? 59 : 242;
              rgbR = Math.round(mixBaseR + (gr - mixBaseR) * pointerMix);
              rgbG = Math.round(mixBaseG + (gg - mixBaseG) * pointerMix);
              rgbB = Math.round(mixBaseB + (gb - mixBaseB) * pointerMix);
            }
          }

          ctx!.beginPath();
          ctx!.arc(x, y, radius, 0, Math.PI * 2);
          ctx!.fillStyle = `rgba(${rgbR}, ${rgbG}, ${rgbB}, ${alpha.toFixed(3)})`;
          ctx!.fill();
        }
      }

      if (!rippleDone && rippleT < 0.92) {
        const ringAlpha = (1 - rippleT) * 0.2;
        ctx!.beginPath();
        ctx!.arc(geom.cx, geom.cy, Math.max(1, currentR - 18), 0, Math.PI * 2);
        ctx!.strokeStyle = isLight
          ? `rgba(15, 23, 42, ${(ringAlpha * 0.85).toFixed(3)})`
          : `rgba(255, 255, 255, ${ringAlpha.toFixed(3)})`;
        ctx!.lineWidth = 1.5;
        ctx!.stroke();
      }
    }

    function tick(now: number) {
      const dt = Math.min(40, now - lastFrame);
      lastFrame = now;

      // Smooth pointer inertia & fade-in/out strength
      const follow = 1 - Math.exp(-0.018 * dt);
      mouse.sx += (mouse.x - mouse.sx) * follow;
      mouse.sy += (mouse.y - mouse.sy) * follow;
      const targetStr = mouse.active ? 1 : 0;
      mouse.strength += (targetStr - mouse.strength) * (1 - Math.exp(-0.014 * dt));

      if (phase === 'loading') {
        const target = clamp01(progressRef.current);
        const speed = target >= 1 ? 0.012 : 0.007;
        smoothProgress += (target - smoothProgress) * (1 - Math.exp(-speed * dt));
        if (target >= 1 && smoothProgress > 0.992) {
          smoothProgress = 1;
          phase = 'folding';
          phaseStart = now;
        }
        setPathWindow(pathU!, 0, smoothProgress * geom.uLead, geom.uTotal);
        setPathWindow(pathC!, 0, smoothProgress * geom.cLead, geom.cTotal);
      } else if (phase === 'folding') {
        const t = clamp01((now - phaseStart) / FOLD_DURATION);
        const e = easeInOutCubic(t);
        setPathWindow(pathU!, e * geom.uLead, geom.uLead + e * (geom.uTotal - geom.uLead), geom.uTotal);
        setPathWindow(pathC!, e * geom.cLead, geom.cLead + e * (geom.cTotal - geom.cLead), geom.cTotal);
        if (t >= 1) {
          phase = 'pop';
          phaseStart = now;
          rippleActive = true;
          rippleStartTime = now;
        }
      } else if (phase === 'pop') {
        const elapsed = now - phaseStart;
        const popT = clamp01(elapsed / POP_DURATION);
        const bounce = popT < 1 ? 1 + 0.16 * Math.sin(popT * Math.PI) * Math.exp(-popT * 1.6) : 1;
        ucGroup!.style.transformOrigin = `${geom.cx}px ${geom.cy}px`;
        ucGroup!.style.transform = `scale(${bounce.toFixed(4)})`;
        if (elapsed >= POP_DURATION + FLY_DELAY) {
          phase = 'fly';
          phaseStart = now;
        }
      } else if (phase === 'fly') {
        const elapsed = now - phaseStart;
        const flyT = clamp01(elapsed / FLY_DURATION);
        const e = easeOutQuint(flyT);
        const tx = geom.dx * e;
        const ty = geom.dy * e;
        const sc = 1 + (geom.targetScale - 1) * e;
        ucGroup!.style.transformOrigin = `${geom.cx}px ${geom.cy}px`;
        ucGroup!.style.transform = `translate(${tx.toFixed(2)}px, ${ty.toFixed(2)}px) scale(${sc.toFixed(4)})`;

        if (elapsed >= CARDS_OFFSET && !cardsTriggered) {
          cardsTriggered = true;
          onEnterRef.current();
        }
        if (flyT >= 1 && !cornerSwapped) {
          cornerSwapped = true;
          phase = 'done';
          ucGroup!.style.opacity = '0';
          onLandedRef.current();
        }
      }

      renderDots(now);
      rafId = requestAnimationFrame(tick);
    }

    rafId = requestAnimationFrame(tick);
    return () => {
      cancelAnimationFrame(rafId);
      window.removeEventListener('pointermove', onPointerMove);
      window.removeEventListener('pointerleave', onPointerLeave);
      window.removeEventListener('blur', onPointerLeave);
      window.removeEventListener('resize', onResize);
    };
  }, [replayKey]);

  return (
    <>
      <canvas
        ref={canvasRef}
        style={{
          position: 'fixed',
          inset: 0,
          width: '100%',
          height: '100%',
          zIndex: 0,
          pointerEvents: 'none',
        }}
      />
      <svg
        xmlns="http://www.w3.org/2000/svg"
        style={{
          position: 'fixed',
          inset: 0,
          width: '100%',
          height: '100%',
          zIndex: 60,
          pointerEvents: 'none',
        }}
      >
        <g ref={groupRef}>
          <path
            ref={pathURef}
            d=""
            fill="none"
            stroke="var(--accent-white)"
            strokeWidth={4}
            strokeLinecap="round"
            strokeLinejoin="round"
            style={{ filter: 'drop-shadow(0 0 8px rgba(15,23,42,0.18))' }}
          />
          <path
            ref={pathCRef}
            d=""
            fill="none"
            stroke="var(--accent-white)"
            strokeWidth={4}
            strokeLinecap="round"
            strokeLinejoin="round"
            style={{ filter: 'drop-shadow(0 0 8px rgba(15,23,42,0.18))' }}
          />
        </g>
      </svg>
    </>
  );
}
