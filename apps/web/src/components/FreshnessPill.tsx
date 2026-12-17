import { freshnessLabel } from "@/lib/staleHoldings";

export function FreshnessPill({
  enabled = true,
  label,
}: {
  enabled?: boolean;
  label: string | null | undefined;
}) {
  const text = freshnessLabel(enabled, label);
  if (!text) return null;
  const tone = text === "feed stalled" ? "pill-warm" : "pill-orange";
  return <span className={`${tone} ml-2`}>{text}</span>;
}
