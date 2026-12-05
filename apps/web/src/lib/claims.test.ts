import { describe, expect, it } from "vitest";
import { applyClaimChoice, isDualClaim, normalizeClaimFlags } from "./claims";

describe("claim flags", () => {
  it("keeps RemixMix and Cencora together", () => {
    const both = applyClaimChoice(applyClaimChoice([], "remix"), "client");
    expect(both).toEqual(["RemixMix", "Cencora"]);
    expect(isDualClaim(both)).toBe(true);
    expect(applyClaimChoice(both, "remix")).toEqual(["Cencora"]);
    expect(isDualClaim(["RemixMix"])).toBe(false);
    expect(isDualClaim(["Cencora"])).toBe(false);
    expect(isDualClaim(["RemixMix", "Client-X"])).toBe(true);
  });

  it("makes Not claiming exclusive, and the reverse", () => {
    const both = ["RemixMix", "Cencora"];
    expect(applyClaimChoice(both, "not")).toEqual(["Not claiming"]);
    expect(applyClaimChoice(["Not claiming"], "remix")).toEqual(["RemixMix"]);
    expect(applyClaimChoice(["Not claiming"], "client")).toEqual(["Cencora"]);
    expect(applyClaimChoice(["RemixMix", "Client-X"], "not")).toEqual(["Not claiming"]);
    expect(applyClaimChoice(["Not claiming"], "not")).toEqual([]);
    expect(normalizeClaimFlags([])).toEqual([]);
    expect(normalizeClaimFlags(["Not claiming", "RemixMix"])).toEqual([]);
    expect(normalizeClaimFlags(["Client-X", "RemixMix", "RemixMix"])).toEqual([
      "RemixMix",
      "Client-X",
    ]);
  });
});
