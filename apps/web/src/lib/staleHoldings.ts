/** Display rules for the stale-holding flag. The API computes the state. */

export const FLAG_PAGES = [
  { page: "assets", route: "/valuations" },
  { page: "investments", route: "/investments" },
  { page: "retirement", route: "/retirement" },
  { page: "review", route: "/review" },
] as const;

export const DASHBOARD_ROUTE = "/";
export const NET_WORTH_ROUTE = "/net-worth";
/** Net worth count links to the assets list. */
export const STALE_LIST_ROUTE = "/valuations" as const;

export interface StaleThresholds {
  sipp_days: number;
  trading_days: number;
  isa_days: number;
  property_days: number;
  crowdcube_days: number;
  pension_days: number;
  other_days: number;
}

export interface ItemFreshness {
  state: "fresh" | "stale" | "feed_stalled" | "unflagged";
  label: string | null;
  days_since_snapshot: number | null;
  threshold_days: number | null;
  latest_snapshot_date: string | null;
  reason: string;
}

export interface StaleHoldingItem extends ItemFreshness {
  financial_item_id: number;
  class: string;
  item_type: string;
  is_active: boolean;
}

export interface StaleFeed {
  kind: "bank" | "broker";
  id: number;
  account_ids: number[];
  state: "fresh" | "feed_stalled";
  label: string | null;
  reason: string;
}

export interface StaleHoldingsSummary {
  enabled: boolean;
  thresholds: StaleThresholds;
  count: number;
  stale_count: number;
  feed_stalled_count: number;
  items: StaleHoldingItem[];
  feeds: StaleFeed[];
}

export function freshnessLabel(
  enabled: boolean,
  label: string | null | undefined
): string | null {
  if (!enabled) return null;
  if (label === "stale" || label === "feed stalled") return label;
  return null;
}

/** Dashboard and net worth count. Null when the switch is off, so the old look returns. */
export function headlineCount(summary: { enabled: boolean; count: number } | undefined): number | null {
  if (!summary?.enabled) return null;
  return summary.count;
}

export function itemFlagLabel(
  summary: StaleHoldingsSummary | undefined,
  itemId: number
): string | null {
  if (!summary?.enabled) return null;
  const row = summary.items.find((i) => i.financial_item_id === itemId);
  return freshnessLabel(true, row?.label);
}

export function brokerFlagLabel(
  summary: StaleHoldingsSummary | undefined,
  brokerId: number
): string | null {
  if (!summary?.enabled) return null;
  const feed = summary.feeds.find((f) => f.kind === "broker" && f.id === brokerId);
  return freshnessLabel(true, feed?.label);
}

export function accountFeedLabel(
  summary: StaleHoldingsSummary | undefined,
  accountId: number
): string | null {
  if (!summary?.enabled) return null;
  const feed = summary.feeds.find(
    (f) => f.kind === "bank" && f.account_ids.includes(accountId)
  );
  return freshnessLabel(true, feed?.label);
}
