/** CSS pixels per wheel event vary between mice, touchpads and line-mode devices. */
export function wheelScale(delta: number, mode: number, height: number) {
  const pixels = delta * (mode === 1 ? 32 : mode === 2 ? height : 1);
  return Math.exp(Math.max(-0.28, Math.min(0.28, pixels * 0.00135)));
}

/** Exponential damping. Do not consume time spent asleep between RAF bursts. */
export function easingStep(ms: number, timeConstant: number) {
  return -Math.expm1(-Math.max(0, ms) / timeConstant);
}
