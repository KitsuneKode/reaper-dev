// Standard 8×8 Bayer ordered dithering threshold matrix (0..63).
const BAYER_8X8: readonly number[] = [
  0, 32, 8, 40, 2, 34, 10, 42, 48, 16, 56, 24, 50, 18, 58, 26, 12, 44, 4, 36, 14, 46, 6, 38, 60, 28,
  52, 20, 62, 30, 54, 22, 3, 35, 11, 43, 1, 33, 9, 41, 51, 19, 59, 27, 49, 17, 57, 25, 15, 47, 7,
  39, 13, 45, 5, 37, 63, 31, 55, 23, 61, 29, 53, 21,
];

export const DITHER_STEPS = 16;

function buildBayerMaskUri(step: number): string {
  const coverage = Math.max(0, Math.min(1, 1 - step / DITHER_STEPS));
  const threshold = Math.round(coverage * 64);
  let rects = "";
  for (let i = 0; i < 64; i++) {
    if (BAYER_8X8[i]! < threshold) {
      const x = i & 7;
      const y = i >> 3;
      rects += `<rect x="${x}" y="${y}" width="1" height="1"/>`;
    }
  }
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8" viewBox="0 0 8 8" shape-rendering="crispEdges"><g fill="black">${rects}</g></svg>`;
  return `url("data:image/svg+xml,${encodeURIComponent(svg)}")`;
}

export const BAYER_MASK_STEPS: readonly string[] = Array.from(
  { length: DITHER_STEPS + 1 },
  (_, i) => buildBayerMaskUri(i),
);

export function bayerStepForPercent(pct: number): number {
  const clamped = Math.max(0, Math.min(100, Math.round(pct)));
  return Math.min(DITHER_STEPS, Math.max(0, Math.round((clamped / 100) * DITHER_STEPS)));
}
