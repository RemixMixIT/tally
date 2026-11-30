import { createFileRoute, Link } from "@tanstack/react-router";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Receipt } from "lucide-react";
import { api } from "@/lib/api";

export const Route = createFileRoute("/receipts")({
  component: ReceiptsPage,
});

type Filter = "needs" | "pending" | "all";

interface PendingReceipt {
  id: number;
  photo_id: string;
  extracted_amount: number | null;
  extracted_date: number | null;
  extracted_supplier: string | null;
  status: string;
  linked_transaction_id: number | null;
  flagged_for_review: boolean;
  account_scope: string | null;
  payment_kind: string | null;
  detail_source: string | null;
  ocr_text: string | null;
  needs_details: boolean;
}

interface SaveResult {
  pending_receipt: PendingReceipt;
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
    const message = String((err as { message: string }).message);
    return message.slice(0, 240);
  }
  return "Could not save";
}

function outcome(row: PendingReceipt): string {
  if (row.status === "matched" && row.linked_transaction_id != null) {
    return `Linked to transaction #${row.linked_transaction_id}.`;
  }
  if (row.status === "cash" && !row.flagged_for_review) {
    return "Recorded as cash. Not flagged.";
  }
  if (row.payment_kind === "account" && row.status === "unmatched") {
    return "No matching card transaction within 3 days. Left pending and flagged.";
  }
  if (row.needs_details) {
    return "Saved. Amount, date, merchant, payment, or account is still missing.";
  }
  return "Saved.";
}

function ReceiptsPage() {
  const receipts = useQuery({
    queryKey: ["pending-receipts"],
    queryFn: () =>
      api.get<{ pending_receipts: PendingReceipt[] }>("/api/pending-receipts"),
  });
  const [filter, setFilter] = useState<Filter>("needs");
  const rows = receipts.data?.pending_receipts ?? [];
  const needs = rows.filter((row) => row.needs_details).length;
  const shown = rows.filter((row) => {
    if (filter === "needs") return row.needs_details;
    if (filter === "pending") return row.status !== "matched" || row.flagged_for_review;
    return true;
  });

  return (
    <div className="p-6 max-w-5xl">
      <header className="mb-6">
        <p className="text-[10px] uppercase tracking-widest text-mid mb-1 flex items-center gap-1.5">
          <Receipt className="size-3.5" /> Receipts
        </p>
        <h1 className="text-2xl font-extrabold tracking-tight">Receipt details</h1>
        <p className="text-sm text-mid mt-2 max-w-xl">
          Fill any amount, date, merchant, cash or card, and business or personal
          that the scan missed. Save stores your values, keeps the original OCR
          text, and matches a card payment straight away: exact amount, within 3
          days. Claim flags stay on{" "}
          <Link to="/claims" className="underline">
            Claims
          </Link>
          .
        </p>
      </header>

      <div className="flex flex-wrap gap-2 mb-4">
        <FilterButton
          active={filter === "needs"}
          onClick={() => setFilter("needs")}
          label={`Needs details (${needs})`}
        />
        <FilterButton
          active={filter === "pending"}
          onClick={() => setFilter("pending")}
          label="Pending or flagged"
        />
        <FilterButton
          active={filter === "all"}
          onClick={() => setFilter("all")}
          label={`All (${rows.length})`}
        />
      </div>

      {receipts.isLoading && <p className="text-sm text-mid">Loading</p>}
      {receipts.isError && (
        <p className="text-sm text-orange">Could not load receipts.</p>
      )}
      {!receipts.isLoading && shown.length === 0 && (
        <div className="card p-5 text-sm text-mid">
          {filter === "needs"
            ? "No receipts still need details."
            : "No receipts in this list."}
        </div>
      )}

      <ul className="space-y-4">
        {shown.map((row) => (
          <ReceiptCard key={`${row.id}-${row.updated_at}`} row={row} />
        ))}
      </ul>
    </div>
  );
}

function FilterButton({
  active,
  onClick,
  label,
}: {
  active: boolean;
  onClick: () => void;
  label: string;
}) {
  return (
    <button
      type="button"
      className={active ? "btn-secondary text-xs" : "btn-ghost text-xs"}
      onClick={onClick}
    >
      {label}
    </button>
  );
}

function ReceiptCard({ row }: { row: PendingReceipt }) {
  const qc = useQueryClient();
  const [amount, setAmount] = useState(pounds(row.extracted_amount));
  const [date, setDate] = useState(dateInput(row.extracted_date));
  const [supplier, setSupplier] = useState(row.extracted_supplier ?? "");
  const [payment, setPayment] = useState(row.payment_kind ?? "unknown");
  const [scope, setScope] = useState(row.account_scope ?? "");
  const [note, setNote] = useState("");
  const [imageFailed, setImageFailed] = useState(false);

  const save = useMutation({
    mutationFn: () =>
      api.put<SaveResult>(`/api/pending-receipts/${row.id}/details`, {
        amount,
        date,
        supplier,
        payment_kind: payment,
        account_scope: scope,
      }),
    onSuccess: (result) => {
      setNote(outcome(result.pending_receipt));
      qc.invalidateQueries({ queryKey: ["pending-receipts"] });
    },
  });
  const unlink = useMutation({
    mutationFn: () =>
      api.post<SaveResult>(`/api/pending-receipts/${row.id}/unlink`),
    onSuccess: (result) => {
      setNote("Unlinked. Save again to match a different transaction.");
      setAmount(pounds(result.pending_receipt.extracted_amount));
      setDate(dateInput(result.pending_receipt.extracted_date));
      qc.invalidateQueries({ queryKey: ["pending-receipts"] });
    },
  });

  const sourceLabel = row.detail_source === "manual" ? "Manual" : "OCR";

  return (
    <li className="card p-4">
      <div className="flex flex-col md:flex-row gap-4">
        <div className="w-full md:w-44 shrink-0">
          {imageFailed ? (
            <div className="w-full h-44 grid place-items-center rounded bg-soft text-xs text-mid">
              No thumbnail
            </div>
          ) : (
            <img
              src={`/api/pending-receipts/${row.id}/image`}
              alt="Receipt"
              className="w-full h-44 object-contain rounded bg-soft"
              onError={() => setImageFailed(true)}
            />
          )}
          <p className="text-[10px] text-mid mt-1">Thumbnail via Immich</p>
        </div>
        <form
          className="flex-1 grid gap-3 sm:grid-cols-2"
          onSubmit={(event) => {
            event.preventDefault();
            setNote("");
            save.mutate();
          }}
        >
          <div className="sm:col-span-2 flex flex-wrap items-center gap-2">
            <p className="font-semibold">Receipt #{row.id}</p>
            <span className={row.flagged_for_review ? "pill-orange" : "pill-green"}>
              {row.status}
            </span>
            <span className="pill-grey">{sourceLabel}</span>
            {row.needs_details && <span className="pill-warm">Needs details</span>}
          </div>
          <label className="text-xs text-mid">
            Amount (pounds)
            <input
              className="input mt-1 w-full"
              inputMode="decimal"
              value={amount}
              placeholder="0.00"
              onChange={(event) => setAmount(event.target.value)}
            />
          </label>
          <label className="text-xs text-mid">
            Date
            <input
              className="input mt-1 w-full"
              type="date"
              value={date}
              onChange={(event) => setDate(event.target.value)}
            />
          </label>
          <label className="text-xs text-mid sm:col-span-2">
            Merchant
            <input
              className="input mt-1 w-full"
              value={supplier}
              onChange={(event) => setSupplier(event.target.value)}
            />
          </label>
          <label className="text-xs text-mid">
            Payment
            <select
              className="input mt-1 w-full"
              value={payment}
              onChange={(event) => setPayment(event.target.value)}
            >
              <option value="unknown">Not set</option>
              <option value="cash">Cash</option>
              <option value="account">Card awaiting statement</option>
            </select>
          </label>
          <label className="text-xs text-mid">
            Account
            <select
              className="input mt-1 w-full"
              value={scope}
              onChange={(event) => setScope(event.target.value)}
            >
              <option value="">Not set</option>
              <option value="business">Business</option>
              <option value="personal">Personal</option>
            </select>
          </label>
          <div className="sm:col-span-2 flex flex-wrap items-center gap-2">
            <button className="btn-cta text-sm" type="submit" disabled={save.isPending}>
              {save.isPending ? "Saving" : "Save and match"}
            </button>
            {row.linked_transaction_id != null && (
              <button
                className="btn-ghost text-sm"
                type="button"
                disabled={unlink.isPending}
                onClick={() => unlink.mutate()}
              >
                Unlink
              </button>
            )}
            {row.linked_transaction_id != null && (
              <span className="text-xs text-mid">
                Linked to transaction #{row.linked_transaction_id}
              </span>
            )}
          </div>
          {note && <p className="sm:col-span-2 text-sm">{note}</p>}
          {save.isError && (
            <p className="sm:col-span-2 text-xs text-orange">{errorText(save.error)}</p>
          )}
          {unlink.isError && (
            <p className="sm:col-span-2 text-xs text-orange">{errorText(unlink.error)}</p>
          )}
          <details className="sm:col-span-2 text-xs text-mid">
            <summary>Original OCR text</summary>
            <pre className="mt-2 whitespace-pre-wrap font-mono text-[11px]">
              {row.ocr_text && row.ocr_text.trim()
                ? row.ocr_text
                : "No OCR text was stored for this receipt."}
            </pre>
          </details>
        </form>
      </div>
    </li>
  );
}
