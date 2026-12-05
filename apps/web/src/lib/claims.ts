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
