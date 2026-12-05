import { deriveClaimSummary, PURPOSES, type PayingSide } from "@/lib/claims";

export function PurposeChoice({
  purpose,
  paying,
  disabled,
  name,
  onChange,
}: {
  purpose: string | null;
  paying: PayingSide;
  disabled?: boolean;
  name: string;
  onChange: (next: string | null) => void;
}) {
  const summary = deriveClaimSummary(purpose, paying);

  return (
    <div className="space-y-2">
      <div className="flex flex-wrap gap-3">
        {PURPOSES.map((label) => (
          <label key={label} className="inline-flex items-center gap-2 text-sm">
            <input
              type="radio"
              name={name}
              className="accent-green"
              checked={purpose === label}
              disabled={disabled}
              onClick={(event) => {
                event.preventDefault();
                onChange(purpose === label ? null : label);
              }}
              onChange={() => undefined}
            />
            {label}
          </label>
        ))}
      </div>
      <p className="text-xs text-mid">{summary}</p>
    </div>
  );
}
