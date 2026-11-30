/** Same-origin receipt image paths. The browser never receives an Immich URL or key. */

const MIN_SCALE = 0.4;
const MAX_SCALE = 6;

export function receiptImagePaths(id: number): { thumbnail: string; full: string } {
  const base = `/api/pending-receipts/${id}`;
  return {
    thumbnail: `${base}/image`,
    full: `${base}/full`,
  };
}

export function nextScale(current: number, factor: number): number {
  if (!Number.isFinite(current) || !Number.isFinite(factor) || factor <= 0) {
    return 1;
  }
  return Math.min(MAX_SCALE, Math.max(MIN_SCALE, current * factor));
}

export function scaleFromPinch(
  startScale: number,
  startDistance: number,
  distance: number,
): number {
  if (startDistance <= 0) return nextScale(startScale, 1);
  return nextScale(startScale, distance / startDistance);
}

export function nextRotation(current: number): number {
  const turns = ((current % 360) + 360) % 360;
  return (turns + 90) % 360;
}
