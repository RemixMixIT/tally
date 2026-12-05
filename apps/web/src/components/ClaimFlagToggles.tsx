import { applyClaimChoice, CLAIM_CHOICES, isChoiceOn, isDualClaim, type ClaimChoice } from "@/lib/claims";

const CHOICE_BY_LABEL: Record<(typeof CLAIM_CHOICES)[number], ClaimChoice> = {
  "Not claiming": "not",
  RemixMix: "remix",
  Cencora: "client",
};

export function ClaimFlagToggles({
  flags,
  disabled,
  onChange,
}: {
  flags: readonly string[];
  disabled?: boolean;
  onChange: (next: string[]) => void;
}) {
  const nothingChosen = flags.length === 0;

  return (
    <div className="space-y-2">
      <div className="flex flex-wrap gap-3">
        {CLAIM_CHOICES.map((label) => {
          const choice = CHOICE_BY_LABEL[label];
          return (
            <label key={label} className="inline-flex items-center gap-2 text-sm">
              <input
                type="checkbox"
                className="accent-green"
                checked={isChoiceOn(flags, choice)}
                disabled={disabled}
                onChange={() => onChange(applyClaimChoice(flags, choice))}
              />
              {label}
            </label>
          );
        })}
      </div>
      {nothingChosen && (
        <p className="text-xs text-mid">Nothing chosen yet. That is not the same as Not claiming.</p>
      )}
      {isChoiceOn(flags, "not") && (
        <p className="text-xs text-mid">Not claiming. RemixMix and Cencora are clear.</p>
      )}
      {isDualClaim(flags) && (
        <p className="text-xs text-mid">
          Dual claim. RemixMix and Cencora are both set. Each pack counts this item once.
        </p>
      )}
    </div>
  );
}
