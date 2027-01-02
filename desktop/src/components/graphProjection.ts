/** PCA is already centered. One scale preserves angles and distance ratios.
 * Reserve a narrow margin for records without an embedding (radius 0.46).
 */
export function projectionScale(points: readonly { xyz: readonly number[] }[]): number {
  let radius = 0;
  for (const { xyz } of points) {
    radius = Math.max(radius, Math.hypot(xyz[0], xyz[1], xyz[2]));
  }
  return radius > 0 ? 0.41 / radius : 1;
}

export function graphCoordinate(normalized: number, extent: number): number {
  return (normalized - 0.5) * 2 * extent;
}
