export const CLAIM_FLAG_NOT = "Not claiming";
export const CLAIM_FLAG_REMIXMIX = "RemixMix";
export const CLAIM_FLAG_CLIENT = "Cencora";
/** Stored client flag from before this choice. It is not shown and is not renamed. */
export const CLAIM_FLAG_CLIENT_LEGACY = "Client-X";

export const CLAIM_CHOICES = [
  CLAIM_FLAG_NOT,
  CLAIM_FLAG_REMIXMIX,
  CLAIM_FLAG_CLIENT,
] as const;

export type ClaimChoice = "not" | "remix" | "client";

export function isClientFlag(flag: string): boolean {
  return flag === CLAIM_FLAG_CLIENT || flag === CLAIM_FLAG_CLIENT_LEGACY;
}

export function partyLabel(party: string): string {
  return party === CLAIM_FLAG_CLIENT_LEGACY ? CLAIM_FLAG_CLIENT : party;
}

function clientToken(flags: readonly string[]): string | null {
  if (flags.includes(CLAIM_FLAG_CLIENT_LEGACY)) return CLAIM_FLAG_CLIENT_LEGACY;
  if (flags.includes(CLAIM_FLAG_CLIENT)) return CLAIM_FLAG_CLIENT;
  return null;
}

/**
 * Tick one choice. Not claiming clears RemixMix and Cencora.
 * RemixMix or Cencora clears Not claiming. The two claim boxes can both be on.
 * A stored Client-X token stays Client-X until that box is turned off.
 * Turning Not claiming off, with nothing else selected, is not yet decided.
 */
export function applyClaimChoice(flags: readonly string[], choice: ClaimChoice): string[] {
  const hasNot = flags.includes(CLAIM_FLAG_NOT);
  const hasRemix = flags.includes(CLAIM_FLAG_REMIXMIX);
  const client = clientToken(flags);
  if (choice === "not") {
    if (hasNot && !hasRemix && client == null) return [];
    return [CLAIM_FLAG_NOT];
  }
  const nextRemix = choice === "remix" ? !hasRemix : hasRemix;
  const nextClient = choice === "client" ? (client == null ? CLAIM_FLAG_CLIENT : null) : client;
  const out: string[] = [];
  if (nextRemix) out.push(CLAIM_FLAG_REMIXMIX);
  if (nextClient) out.push(nextClient);
  return out;
}

export function isChoiceOn(flags: readonly string[], choice: ClaimChoice): boolean {
  if (choice === "not") return flags.includes(CLAIM_FLAG_NOT);
  if (choice === "remix") return flags.includes(CLAIM_FLAG_REMIXMIX);
  return flags.some(isClientFlag);
}

/** Keep a valid stored set. A mix of Not claiming and a claim is not valid. */
export function normalizeClaimFlags(flags: readonly string[]): string[] {
  if (flags.includes(CLAIM_FLAG_NOT)) {
    const claim = flags.some((flag) => flag === CLAIM_FLAG_REMIXMIX || isClientFlag(flag));
    return claim ? [] : [CLAIM_FLAG_NOT];
  }
  const out: string[] = [];
  if (flags.includes(CLAIM_FLAG_REMIXMIX)) out.push(CLAIM_FLAG_REMIXMIX);
  const client = clientToken(flags);
  if (client) out.push(client);
  return out;
}

export function isDualClaim(flags: readonly string[]): boolean {
  return flags.includes(CLAIM_FLAG_REMIXMIX) && flags.some(isClientFlag);
}

export const PURPOSE_PERSONAL = "Personal";
export const PURPOSE_REMIX = "RemixMix";
export const PURPOSE_CENCORA = "Cencora";

export const PURPOSES = [PURPOSE_PERSONAL, PURPOSE_REMIX, PURPOSE_CENCORA] as const;

export type PurposeName = (typeof PURPOSES)[number];
export type PayingSide = "business" | "personal" | "unknown";

const CANONICAL_ACCOUNT_TYPES = new Set([
  "current",
  "savings",
  "credit_card",
  "business_current",
  "business_savings",
  "business_credit_card",
  "sipp",
  "isa",
  "workplace_pension",
  "frozen_pension",
  "trading_account",
  "investment",
  "premium_bonds",
  "mortgage",
  "tax_liability",
  "property",
  "receivables",
  "multi_currency",
]);

export const SUMMARY_NOT_DECIDED = "Nothing chosen yet.";
export const SUMMARY_NO_CLAIM = "No claim.";
export const SUMMARY_BUSINESS = "Business expense, no claim";
export const SUMMARY_REMIX = "Claim from RemixMix";
export const SUMMARY_BOTH = "Claim from RemixMix and a Cencora claim. Counted once.";
export const SUMMARY_CLIENT = "Cencora claim";
export const SUMMARY_WAITING = "Waiting on payment account";

export function payingSideOfAccount(account: {
  account_type?: string | null;
  display_name?: string | null;
  custom_display_name?: string | null;
} | null): PayingSide {
  if (!account) return "unknown";
  const kind = (account.account_type ?? "").trim().toLowerCase();
  if (kind && CANONICAL_ACCOUNT_TYPES.has(kind)) {
    return kind.startsWith("business") ? "business" : "personal";
  }
  const blob = `${account.display_name ?? ""} ${account.custom_display_name ?? ""}`.toLowerCase();
  if (blob.includes("tide") || blob.includes("capital on tap") || blob.includes("capitalontap")) {
    return "business";
  }
  return "personal";
}

export function payingSideOfReceipt(input: {
  linked: boolean;
  linkedBusiness?: boolean | null;
  paymentKind?: string | null;
  accountScope?: string | null;
}): PayingSide {
  if (input.linked) {
    if (input.linkedBusiness == null) return "unknown";
    return input.linkedBusiness ? "business" : "personal";
  }
  const kind = (input.paymentKind ?? "").trim().toLowerCase();
  if (kind === "" || kind === "unknown") return "unknown";
  if (kind === "cash") return "personal";
  if (kind === "account") {
    const scope = (input.accountScope ?? "").trim().toLowerCase();
    if (scope === "business") return "business";
    if (scope === "personal") return "personal";
    return "unknown";
  }
  return "unknown";
}

export function deriveClaimSummary(purpose: string | null | undefined, paying: PayingSide): string {
  if (purpose !== PURPOSE_PERSONAL && purpose !== PURPOSE_REMIX && purpose !== PURPOSE_CENCORA) {
    return SUMMARY_NOT_DECIDED;
  }
  if (purpose === PURPOSE_PERSONAL) return SUMMARY_NO_CLAIM;
  if (paying === "unknown") return SUMMARY_WAITING;
  if (purpose === PURPOSE_REMIX && paying === "business") return SUMMARY_BUSINESS;
  if (purpose === PURPOSE_REMIX) return SUMMARY_REMIX;
  if (paying === "personal") return SUMMARY_BOTH;
  return SUMMARY_CLIENT;
}
