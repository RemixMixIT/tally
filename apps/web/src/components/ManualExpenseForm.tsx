import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { PurposeChoice } from "@/components/PurposeChoice";
import { payingSideOfReceipt, type PayingSide } from "@/lib/claims";
import { api } from "@/lib/api";
import { formatDate, formatMoney } from "@/lib/format";
import type { Category } from "@/types/api";

export interface ManualExpenseRow {
  id: number;
  extracted_amount: number | null;
  extracted_date: number | null;
  extracted_supplier: string | null;
  status: string;
  flagged_for_review?: boolean;
  linked_transaction_id: number | null;
  payment_kind: string | null;
  account_scope: string | null;
  currency: string | null;
  original_amount_cents: number | null;
  category_id: number | null;
  client_name: string | null;
  notes: string | null;
  claim_flags: string[];
  purpose: string | null;
  paying: PayingSide;
  on_final_pack: boolean;
}

interface DuplicateWarning {
  id: number;
  merchant: string | null;
  date: number | null;
  amount_cents: number | null;
}

interface SaveResponse {
  manual_expense: ManualExpenseRow;
  duplicates: DuplicateWarning[];
}

function pounds(cents: number | null): string {
  if (cents == null) return "";
  return (cents / 100).toFixed(2);
}

function dateInput(unix: number | null): string {
  if (unix == null) return "";
  const d = new Date(unix * 1000);
  const y = d.getUTCFullYear();
  const m = String(d.getUTCMonth() + 1).padStart(2, "0");
  const day = String(d.getUTCDate()).padStart(2, "0");
  return `${y}-${m}-${day}`;
}

function errorText(err: unknown): string {
  if (err && typeof err === "object" && "message" in err) {
    return String((err as { message: string }).message).slice(0, 240);
  }
  return "Could not save";
}

export function AddManualExpense({
  className,
  onSaved,
}: {
  className?: string;
  onSaved?: () => void;
}) {
  const [open, setOpen] = useState(false);
  return (
    <div className={className}>
      <button type="button" className="btn-secondary text-sm" onClick={() => setOpen((v) => !v)}>
        Add expense (no receipt)
      </button>
      {open && (
        <div className="card p-4 mt-3">
          <ManualExpenseForm onDone={() => setOpen(false)} onSaved={onSaved} />
        </div>
      )}
    </div>
  );
}

export function ManualExpenseForm({
  row,
  onDone,
  onSaved,
}: {
  row?: ManualExpenseRow;
  onDone?: () => void;
  onSaved?: () => void;
}) {
  const qc = useQueryClient();
  const categories = useQuery({
    queryKey: ["categories"],
    queryFn: () => api.get<{ categories: Category[] }>("/api/categories"),
  });
  const [date, setDate] = useState(dateInput(row?.extracted_date ?? null));
  const [merchant, setMerchant] = useState(row?.extracted_supplier ?? "");
  const [amount, setAmount] = useState(pounds(row?.extracted_amount ?? null));
  const [currency, setCurrency] = useState(row?.currency ?? "GBP");
  const [originalAmount, setOriginalAmount] = useState(pounds(row?.original_amount_cents ?? null));
  const [payment, setPayment] = useState(row?.payment_kind ?? "account");
  const [scope, setScope] = useState(row?.account_scope ?? "business");
  const [categoryId, setCategoryId] = useState(row?.category_id ? String(row.category_id) : "");
  const [client, setClient] = useState(row?.client_name ?? "");
  const [notes, setNotes] = useState(row?.notes ?? "");
  const [purpose, setPurpose] = useState<string | null>(row?.purpose ?? null);
  const [voidReason, setVoidReason] = useState("");
  const [duplicates, setDuplicates] = useState<DuplicateWarning[]>([]);
  const locked = row?.on_final_pack ?? false;
  const foreign = currency.trim().toUpperCase() !== "GBP" && currency.trim() !== "";

  const save = useMutation({
    mutationFn: () => {
      const body = {
        date,
        merchant,
        amount,
        currency,
        original_amount: foreign ? originalAmount : "",
        payment_kind: payment,
        account_scope: scope,
        category_id: categoryId ? Number(categoryId) : null,
        purpose,
        set_purpose: true,
        client,
        notes,
      };
      if (row) return api.put<SaveResponse>(`/api/manual-expenses/${row.id}`, body);
      return api.post<SaveResponse>("/api/manual-expenses", body);
    },
    onSuccess: (result) => {
      setDuplicates(result.duplicates ?? []);
      qc.invalidateQueries({ queryKey: ["pending-receipts"] });
      qc.invalidateQueries({ queryKey: ["claim-packs"] });
      onSaved?.();
    },
  });

  const voidExpense = useMutation({
    mutationFn: () =>
      api.post(`/api/manual-expenses/${row?.id}/void`, { reason: voidReason }),
    onSuccess: () => {
      qc.invalidateQueries({ queryKey: ["pending-receipts"] });
      qc.invalidateQueries({ queryKey: ["claim-packs"] });
      onDone?.();
    },
  });

  return (
    <form
      className="grid gap-3 sm:grid-cols-2"
      onSubmit={(event) => {
        event.preventDefault();
        if (!locked) save.mutate();
      }}
    >
      <label className="text-xs text-mid">
        Date
        <input
          className="input mt-1 w-full"
          type="date"
          required
          disabled={locked}
          value={date}
          onChange={(event) => setDate(event.target.value)}
        />
      </label>
      <label className="text-xs text-mid">
        Amount (GBP)
        <input
          className="input mt-1 w-full"
          inputMode="decimal"
          required
          disabled={locked}
          value={amount}
          placeholder="0.00"
          onChange={(event) => setAmount(event.target.value)}
        />
      </label>
      <label className="text-xs text-mid sm:col-span-2">
        Merchant
        <input
          className="input mt-1 w-full"
          required
          disabled={locked}
          value={merchant}
          onChange={(event) => setMerchant(event.target.value)}
        />
      </label>
      <label className="text-xs text-mid">
        Currency
        <input
          className="input mt-1 w-full"
          maxLength={3}
          disabled={locked}
          value={currency}
          onChange={(event) => setCurrency(event.target.value.toUpperCase())}
        />
      </label>
      {foreign && (
        <label className="text-xs text-mid">
          Original amount
          <input
            className="input mt-1 w-full"
            inputMode="decimal"
            required
            disabled={locked}
            value={originalAmount}
            placeholder="0.00"
            onChange={(event) => setOriginalAmount(event.target.value)}
          />
        </label>
      )}
      <label className="text-xs text-mid">
        Payment
        <select
          className="input mt-1 w-full"
          disabled={locked}
          value={payment}
          onChange={(event) => setPayment(event.target.value)}
        >
          <option value="cash">Cash</option>
          <option value="account">Card awaiting statement</option>
          <option value="unknown">Unknown</option>
        </select>
      </label>
      <label className="text-xs text-mid">
        Account
        <select
          className="input mt-1 w-full"
          disabled={locked}
          value={scope}
          onChange={(event) => setScope(event.target.value)}
        >
          <option value="business">Business</option>
          <option value="personal">Personal</option>
        </select>
      </label>
      <label className="text-xs text-mid">
        Category
        <select
          className="input mt-1 w-full"
          disabled={locked}
          value={categoryId}
          onChange={(event) => setCategoryId(event.target.value)}
        >
          <option value="">None</option>
          {(categories.data?.categories ?? []).map((cat) => (
            <option key={cat.id} value={cat.id}>
              {cat.name}
            </option>
          ))}
        </select>
      </label>
      <label className="text-xs text-mid">
        Client
        <input
          className="input mt-1 w-full"
          disabled={locked}
          value={client}
          onChange={(event) => setClient(event.target.value)}
        />
      </label>
      <label className="text-xs text-mid sm:col-span-2">
        Notes
        <textarea
          className="input mt-1 w-full"
          rows={2}
          disabled={locked}
          value={notes}
          onChange={(event) => setNotes(event.target.value)}
        />
      </label>
      <div className="sm:col-span-2">
        <PurposeChoice
          name={row ? `expense-purpose-${row.id}` : "expense-purpose-new"}
          purpose={purpose}
          paying={
            row?.linked_transaction_id != null
              ? row.paying
              : payingSideOfReceipt({
                  linked: false,
                  paymentKind: payment,
                  accountScope: scope,
                })
          }
          disabled={locked || save.isPending}
          onChange={setPurpose}
        />
      </div>
      <div className="sm:col-span-2 flex flex-wrap items-center gap-2">
        <button className="btn-cta text-sm" type="submit" disabled={locked || save.isPending}>
          {save.isPending ? "Saving" : row ? "Save" : "Save expense"}
        </button>
        {onDone && (
          <button className="btn-ghost text-sm" type="button" onClick={onDone}>
            Close
          </button>
        )}
        {row?.linked_transaction_id != null && (
          <span className="text-xs text-mid">Linked to transaction #{row.linked_transaction_id}</span>
        )}
      </div>
      {locked && (
        <p className="sm:col-span-2 text-xs text-mid">
          On a final pack. It cannot be edited or voided.
        </p>
      )}
      {duplicates.length > 0 && (
        <div className="sm:col-span-2 text-sm">
          <p>Possible duplicate. Nothing was merged.</p>
          <ul className="mt-1 text-xs text-mid">
            {duplicates.map((dup) => (
              <li key={dup.id}>
                {dup.merchant || "Expense"} {dup.date != null ? formatDate(dup.date) : ""}{" "}
                {dup.amount_cents != null ? formatMoney(dup.amount_cents, "GBP") : ""}
              </li>
            ))}
          </ul>
        </div>
      )}
      {save.isError && <p className="sm:col-span-2 text-xs text-orange">{errorText(save.error)}</p>}
      {row && !locked && (
        <div className="sm:col-span-2 flex flex-wrap items-end gap-2 pt-2">
          <label className="text-xs text-mid flex-1">
            Void reason
            <input
              className="input mt-1 w-full"
              value={voidReason}
              onChange={(event) => setVoidReason(event.target.value)}
            />
          </label>
          <button
            className="btn-ghost text-sm"
            type="button"
            disabled={voidExpense.isPending}
            onClick={() => voidExpense.mutate()}
          >
            Void
          </button>
        </div>
      )}
      {voidExpense.isError && (
        <p className="sm:col-span-2 text-xs text-orange">{errorText(voidExpense.error)}</p>
      )}
    </form>
  );
}

export function ManualExpenseCard({ row }: { row: ManualExpenseRow }) {
  return (
    <li className="card p-4">
      <div className="flex flex-wrap items-center gap-2 mb-3">
        <p className="font-semibold">{row.extracted_supplier || `Expense #${row.id}`}</p>
        <span className="pill-grey">Manual</span>
        <span className={row.flagged_for_review ? "pill-orange" : "pill-green"}>{row.status}</span>
      </div>
      <ManualExpenseForm row={row} />
    </li>
  );
}
