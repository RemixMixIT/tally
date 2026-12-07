import { describe, expect, it } from "vitest";
import {
  FLAG_PAGES,
  NET_WORTH_ROUTE,
  STALE_LIST_ROUTE,
  accountFeedLabel,
  brokerFlagLabel,
  freshnessLabel,
  headlineCount,
  itemFlagLabel,
  type StaleHoldingsSummary,
} from "./staleHoldings";

const summary: StaleHoldingsSummary = {
  enabled: true,
  thresholds: {
    sipp_days: 7,
    trading_days: 7,
    isa_days: 35,
    property_days: 190,
    crowdcube_days: 365,
    pension_days: 365,
    other_days: 90,
  },
  count: 2,
  stale_count: 2,
  feed_stalled_count: 1,
  items: [
    {
      financial_item_id: 1,
      class: "pension",
      item_type: "sipp",
      is_active: true,
      state: "fresh",
      label: null,
      days_since_snapshot: 1,
      threshold_days: 7,
      latest_snapshot_date: "2026-12-04",
      reason: "within_threshold",
    },
    {
      financial_item_id: 2,
      class: "trading",
      item_type: "trading_account",
      is_active: true,
      state: "feed_stalled",
      label: "feed stalled",
      days_since_snapshot: 90,
      threshold_days: 7,
      latest_snapshot_date: "2026-09-06",
      reason: "feed_stalled",
    },
    {
      financial_item_id: 3,
      class: "mortgage",
      item_type: "interest_only",
      is_active: true,
      state: "stale",
      label: "stale",
      days_since_snapshot: null,
      threshold_days: 90,
      latest_snapshot_date: null,
      reason: "never_valued",
    },
    {
      financial_item_id: 4,
      class: "property",
      item_type: "residential",
      is_active: false,
      state: "stale",
      label: "stale",
      days_since_snapshot: 1,
      threshold_days: 190,
      latest_snapshot_date: "2026-12-04",
      reason: "inactive",
    },
    {
      financial_item_id: 5,
      class: "cash",
      item_type: "other_cash",
      is_active: true,
      state: "unflagged",
      label: null,
      days_since_snapshot: null,
      threshold_days: null,
      latest_snapshot_date: null,
      reason: "unmapped",
    },
    {
      financial_item_id: 6,
      class: "investment",
      item_type: "gia",
      is_active: true,
      state: "stale",
      label: "stale",
      days_since_snapshot: 100,
      threshold_days: 90,
      latest_snapshot_date: "2026-08-29",
      reason: "past_threshold",
    },
    {
      financial_item_id: 7,
      class: "pension",
      item_type: "sipp",
      is_active: true,
      state: "feed_stalled",
      label: "feed stalled",
      days_since_snapshot: 7,
      threshold_days: 7,
      latest_snapshot_date: "2026-11-28",
      reason: "feed_stalled",
    },
  ],
  feeds: [
    {
      kind: "bank",
      id: 9,
      account_ids: [40],
      state: "feed_stalled",
      label: "feed stalled",
      reason: "feed_stopped",
    },
    {
      kind: "broker",
      id: 3,
      account_ids: [],
      state: "feed_stalled",
      label: "feed stalled",
      reason: "feed_stopped",
    },
    {
      kind: "bank",
      id: 10,
      account_ids: [41],
      state: "fresh",
      label: null,
      reason: "feed_running",
    },
  ],
};

describe("stale holding flag", () => {
  it("shows the flag on the four pages", () => {
    expect(FLAG_PAGES.map((p) => p.page)).toEqual([
      "assets",
      "investments",
      "retirement",
      "review",
    ]);
    expect(FLAG_PAGES.map((p) => p.route)).toEqual([
      "/valuations",
      "/investments",
      "/retirement",
      "/review",
    ]);
  });

  it("returns fresh, stale, and feed stalled labels", () => {
    expect(freshnessLabel(true, null)).toBeNull();
    expect(freshnessLabel(true, "stale")).toBe("stale");
    expect(freshnessLabel(true, "feed stalled")).toBe("feed stalled");
    expect(freshnessLabel(true, "something else")).toBeNull();
    expect(freshnessLabel(false, "stale")).toBeNull();
    expect(freshnessLabel(false, "feed stalled")).toBeNull();
  });

  it("flags never-valued and inactive as stale, and leaves a fresh feed-backed item blank", () => {
    expect(itemFlagLabel(summary, 1)).toBeNull();
    expect(itemFlagLabel(summary, 3)).toBe("stale");
    expect(itemFlagLabel(summary, 4)).toBe("stale");
    expect(itemFlagLabel(summary, 5)).toBeNull();
    expect(itemFlagLabel(summary, 6)).toBe("stale");
  });

  it("shows feed stalled for a Batty-fed item past threshold", () => {
    expect(summary.items.find((i) => i.financial_item_id === 2)?.state).toBe("feed_stalled");
    expect(itemFlagLabel(summary, 2)).toBe("feed stalled");
    expect(summary.items.find((i) => i.financial_item_id === 7)?.state).toBe("feed_stalled");
    expect(itemFlagLabel(summary, 7)).toBe("feed stalled");
    expect(itemFlagLabel(summary, 1)).toBeNull();
  });

  it("uses feed stalled wording for a stopped bank or broker feed", () => {
    expect(accountFeedLabel(summary, 40)).toBe("feed stalled");
    expect(accountFeedLabel(summary, 41)).toBeNull();
    expect(brokerFlagLabel(summary, 3)).toBe("feed stalled");
    expect(brokerFlagLabel(summary, 99)).toBeNull();
  });

  it("counts stale items on the dashboard and links net worth to the list", () => {
    expect(headlineCount(summary)).toBe(2);
    expect(headlineCount({ enabled: false, count: 2 })).toBeNull();
    expect(headlineCount(undefined)).toBeNull();
    expect(STALE_LIST_ROUTE).toBe("/valuations");
    expect(NET_WORTH_ROUTE).toBe("/net-worth");
  });
});
