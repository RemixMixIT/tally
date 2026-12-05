import { describe, expect, it } from "vitest";
import {
  applyClaimChoice,
  deriveClaimSummary,
  isDualClaim,
  normalizeClaimFlags,
  payingSideOfAccount,
  payingSideOfReceipt,
  SUMMARY_BOTH,
  SUMMARY_BUSINESS,
  SUMMARY_CLIENT,
  SUMMARY_NO_CLAIM,
  SUMMARY_REMIX,
  SUMMARY_WAITING,
} from "./claims";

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

describe("purpose and paying account", () => {
  it("works out the six claim cases", () => {
    expect(deriveClaimSummary("Personal", "personal")).toBe(SUMMARY_NO_CLAIM);
    expect(deriveClaimSummary("Personal", "business")).toBe(SUMMARY_NO_CLAIM);
    expect(deriveClaimSummary("RemixMix", "business")).toBe(SUMMARY_BUSINESS);
    expect(deriveClaimSummary("RemixMix", "personal")).toBe(SUMMARY_REMIX);
    expect(deriveClaimSummary("Cencora", "personal")).toBe(SUMMARY_BOTH);
    expect(deriveClaimSummary("Cencora", "business")).toBe(SUMMARY_CLIENT);
  });

  it("waits until the paying account is known", () => {
    expect(deriveClaimSummary("Cencora", "unknown")).toBe(SUMMARY_WAITING);
    expect(deriveClaimSummary("RemixMix", "unknown")).toBe(SUMMARY_WAITING);
    expect(deriveClaimSummary(null, "unknown")).not.toBe(SUMMARY_WAITING);
    expect(
      payingSideOfReceipt({ linked: false, paymentKind: "unknown", accountScope: "business" }),
    ).toBe("unknown");
    expect(payingSideOfReceipt({ linked: false, paymentKind: "cash" })).toBe("personal");
    expect(
      payingSideOfAccount({ account_type: "TRANSACTION", display_name: "Capital on Tap" }),
    ).toBe("business");
    expect(
      payingSideOfAccount({ account_type: "current", display_name: "Tide Current Account" }),
    ).toBe("personal");
  });
});
