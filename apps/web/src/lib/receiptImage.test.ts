import { describe, expect, it } from "vitest";
import {
  nextRotation,
  nextScale,
  receiptImagePaths,
  scaleFromPinch,
} from "./receiptImage";

describe("receipt image proxy paths", () => {
  it("keeps both images on the Tally session proxy", () => {
    const paths = receiptImagePaths(42);
    expect(paths.thumbnail).toBe("/api/pending-receipts/42/image");
    expect(paths.full).toBe("/api/pending-receipts/42/full");
    const joined = `${paths.thumbnail} ${paths.full}`;
    expect(joined).not.toMatch(/immich|api-key|2283|x-api-key/i);
    expect(joined.startsWith("http")).toBe(false);
  });

  it("zooms with buttons and pinch, and rotates by 90 degrees", () => {
    expect(nextScale(1, 1.25)).toBeCloseTo(1.25);
    expect(nextScale(0.4, 0.5)).toBe(0.4);
    expect(nextScale(6, 2)).toBe(6);
    expect(scaleFromPinch(2, 100, 150)).toBeCloseTo(3);
    expect(scaleFromPinch(2, 0, 40)).toBe(2);
    expect(nextRotation(0)).toBe(90);
    expect(nextRotation(270)).toBe(0);
    expect(nextRotation(-90)).toBe(0);
  });
});
