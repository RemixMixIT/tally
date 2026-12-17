import { createFileRoute } from "@tanstack/react-router";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { Receipt } from "lucide-react";
import { AddManualExpense, ManualExpenseCard } from "@/components/ManualExpenseForm";
import { PurposeChoice } from "@/components/PurposeChoice";
import { payingSideOfReceipt, type PayingSide } from "@/lib/claims";
import { api } from "@/lib/api";
import {
  nextRotation,
  nextScale,
  receiptImagePaths,
  scaleFromPinch,
} from "@/lib/receiptImage";

export const Route = createFileRoute("/receipts")({
  component: ReceiptsPage,
});

type Filter = "needs" | "pending" | "all";
type SourceFilter = "all" | "photo" | "email" | "manual";

interface ReceiptFile {
  id: number;
  kind: string;
  filename: string | null;
  content_type: string | null;
  size_bytes: number | null;
  is_primary: boolean;
}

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
  source: string | null;
  intake_ref: string | null;
  email_subject: string | null;
  email_from: string | null;
  email_received_at: number | null;
  primary_file_id: number | null;
  files: ReceiptFile[];
  currency: string | null;
  original_amount_cents: number | null;
  category_id: number | null;
  client_name: string | null;
  notes: string | null;
  claim_flags: string[];
  purpose: string | null;
  paying: PayingSide;
  on_final_pack: boolean;
  updated_at: number;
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
  const [source, setSource] = useState<SourceFilter>("all");
  const rows = receipts.data?.pending_receipts ?? [];
  const needs = rows.filter((row) => row.needs_details).length;
  const shown = rows.filter((row) => {
    if (source !== "all" && sourceKind(row.source) !== source) return false;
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
          that the scan missed. Click a thumbnail to open the full receipt beside
          the fields, then zoom, pan, or rotate it while you type. Save stores your
          values, keeps the original OCR text, and matches a card payment straight
          away: exact amount, within 3 days. Pick Personal, RemixMix or Cencora.
          Tally works out the claim from the account that paid. Saving keeps an
          existing match and the purpose.
        </p>
      </header>

      <AddManualExpense className="mb-4" />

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
      <div className="flex flex-wrap gap-2 mb-4">
        <FilterButton active={source === "all"} onClick={() => setSource("all")} label="All sources" />
        <FilterButton active={source === "photo"} onClick={() => setSource("photo")} label="Photo" />
        <FilterButton active={source === "email"} onClick={() => setSource("email")} label="Email" />
        <FilterButton active={source === "manual"} onClick={() => setSource("manual")} label="Manual" />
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
        {shown.map((row) =>
          row.source === "manual" ? (
            <ManualExpenseCard key={`${row.id}-${row.updated_at}`} row={row} />
          ) : (
            <ReceiptCard key={`${row.id}-${row.updated_at}`} row={row} />
          ),
        )}
      </ul>
    </div>
  );
}

function sourceKind(source: string | null): SourceFilter {
  if (source === "email") return "email";
  if (source === "manual") return "manual";
  return "photo";
}

function sourceBadge(source: string | null): string {
  if (source === "email") return "Email";
  if (source === "manual") return "Manual";
  return "Photo";
}

function receivedLabel(unix: number | null): string {
  if (unix == null) return "";
  const d = new Date(unix * 1000);
  return d.toISOString().replace("T", " ").slice(0, 16) + " UTC";
}

function primaryFile(row: PendingReceipt): ReceiptFile | undefined {
  return (
    row.files?.find((file) => file.id === row.primary_file_id) ??
    row.files?.find((file) => file.is_primary) ??
    row.files?.find((file) => file.kind === "body_html" || file.kind === "attachment")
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

function ReceiptViewer({ src, onClose }: { src: string; onClose: () => void }) {
  const stageRef = useRef<HTMLDivElement>(null);
  const [scale, setScale] = useState(1);
  const [rotation, setRotation] = useState(0);
  const [origin, setOrigin] = useState({ x: 0, y: 0 });
  const pointers = useRef(new Map<number, { x: number; y: number }>());
  const drag = useRef<{ x: number; y: number; ox: number; oy: number } | null>(null);
  const pinch = useRef<{ distance: number; scale: number } | null>(null);
  const live = useRef({ scale: 1, x: 0, y: 0 });
  live.current = { scale, x: origin.x, y: origin.y };

  useEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const onWheel = (event: WheelEvent) => {
      event.preventDefault();
      const factor = event.deltaY < 0 ? 1.12 : 1 / 1.12;
      setScale((current) => nextScale(current, factor));
    };
    stage.addEventListener("wheel", onWheel, { passive: false });
    return () => stage.removeEventListener("wheel", onWheel);
  }, []);

  function pointerDistance(): number {
    const points = [...pointers.current.values()];
    if (points.length < 2) return 0;
    return Math.hypot(points[0].x - points[1].x, points[0].y - points[1].y);
  }

  function onPointerDown(event: React.PointerEvent<HTMLDivElement>) {
    event.currentTarget.setPointerCapture(event.pointerId);
    pointers.current.set(event.pointerId, { x: event.clientX, y: event.clientY });
    if (pointers.current.size >= 2) {
      pinch.current = { distance: pointerDistance(), scale: live.current.scale };
      drag.current = null;
      return;
    }
    drag.current = {
      x: event.clientX,
      y: event.clientY,
      ox: live.current.x,
      oy: live.current.y,
    };
  }

  function onPointerMove(event: React.PointerEvent<HTMLDivElement>) {
    if (!pointers.current.has(event.pointerId)) return;
    pointers.current.set(event.pointerId, { x: event.clientX, y: event.clientY });
    if (pointers.current.size >= 2 && pinch.current) {
      setScale(
        scaleFromPinch(pinch.current.scale, pinch.current.distance, pointerDistance()),
      );
      return;
    }
    if (!drag.current) return;
    setOrigin({
      x: drag.current.ox + (event.clientX - drag.current.x),
      y: drag.current.oy + (event.clientY - drag.current.y),
    });
  }

  function onPointerUp(event: React.PointerEvent<HTMLDivElement>) {
    pointers.current.delete(event.pointerId);
    if (pointers.current.size < 2) pinch.current = null;
    if (pointers.current.size === 0) drag.current = null;
  }

  function reset() {
    setScale(1);
    setRotation(0);
    setOrigin({ x: 0, y: 0 });
  }

  return (
    <div className="rounded border border-thin bg-soft">
      <div className="flex flex-wrap items-center gap-1 p-1">
        <button
          type="button"
          className="btn-ghost px-2 py-1 text-xs"
          aria-label="Zoom out"
          onClick={() => setScale((current) => nextScale(current, 1 / 1.25))}
        >
          −
        </button>
        <span className="w-10 text-center text-[10px] text-mid">{Math.round(scale * 100)}%</span>
        <button
          type="button"
          className="btn-ghost px-2 py-1 text-xs"
          aria-label="Zoom in"
          onClick={() => setScale((current) => nextScale(current, 1.25))}
        >
          +
        </button>
        <button
          type="button"
          className="btn-ghost px-2 py-1 text-xs"
          aria-label="Rotate 90 degrees"
          onClick={() => setRotation((current) => nextRotation(current))}
        >
          Rotate
        </button>
        <button type="button" className="btn-ghost px-2 py-1 text-xs" onClick={reset}>
          Reset
        </button>
        <a
          className="btn-ghost px-2 py-1 text-xs"
          href={src}
          target="_blank"
          rel="noopener noreferrer"
        >
          Open full image
        </a>
        <button type="button" className="btn-ghost ml-auto px-2 py-1 text-xs" onClick={onClose}>
          Close
        </button>
      </div>
      <div
        ref={stageRef}
        className="relative h-[46vh] min-h-56 overflow-hidden touch-none select-none md:h-[32rem]"
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerCancel={onPointerUp}
      >
        <img
          src={src}
          alt="Full receipt"
          draggable={false}
          className="pointer-events-none absolute left-1/2 top-1/2 max-h-full max-w-full"
          style={{
            transform: `translate(-50%, -50%) translate(${origin.x}px, ${origin.y}px) rotate(${rotation}deg) scale(${scale})`,
          }}
        />
      </div>
      <p className="px-2 py-1 text-[10px] text-mid">
        Drag to pan. Scroll or pinch to zoom.
      </p>
    </div>
  );
}

function ReceiptCard({ row }: { row: PendingReceipt }) {
  const qc = useQueryClient();
  const [amount, setAmount] = useState(pounds(row.extracted_amount));
  const [date, setDate] = useState(dateInput(row.extracted_date));
  const [supplier, setSupplier] = useState(row.extracted_supplier ?? "");
  const [payment, setPayment] = useState(row.payment_kind ?? "unknown");
  const [scope, setScope] = useState(row.account_scope ?? (row.source === "email" ? "business" : ""));
  const [note, setNote] = useState("");
  const [purpose, setPurpose] = useState<string | null>(row.purpose ?? null);
  const [imageFailed, setImageFailed] = useState(false);
  const [viewerOpen, setViewerOpen] = useState(false);
  const images = receiptImagePaths(row.id);

  useEffect(() => {
    setPurpose(row.purpose ?? null);
  }, [row.purpose]);

  const savePurpose = useMutation({
    mutationFn: (next: string | null) =>
      api.patch(`/api/pending-receipts/${row.id}`, { purpose: next, set_purpose: true }),
    onSuccess: () => qc.invalidateQueries({ queryKey: ["pending-receipts"] }),
  });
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
  const dismiss = useMutation({
    mutationFn: () => api.post(`/api/pending-receipts/${row.id}/not-a-receipt`),
    onSuccess: () => {
      setNote("Marked as not a receipt.");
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

  const sourceLabel = sourceBadge(row.source);
  const primary = primaryFile(row);
  const fileUrl = primary ? `/api/pending-receipts/${row.id}/files/${primary.id}` : images.full;
  const kind = primary?.content_type ?? "";
  const document = kind.includes("pdf") || kind.includes("html");

  return (
    <li className="card p-4">
      <div className="flex flex-col md:flex-row gap-4">
        <div
          className={
            viewerOpen
              ? "sticky top-0 z-10 w-full shrink-0 bg-card md:static md:w-80"
              : "w-full md:w-44 shrink-0"
          }
        >
          {viewerOpen && document ? (
            <div className="rounded border border-thin bg-soft">
              <div className="flex justify-end p-1">
                <button type="button" className="btn-ghost px-2 py-1 text-xs" onClick={() => setViewerOpen(false)}>
                  Close
                </button>
              </div>
              <iframe title="Receipt file" src={fileUrl} className="h-[32rem] w-full bg-white" />
            </div>
          ) : imageFailed || (row.source === "email" && !kind.startsWith("image/")) ? (
            <button
              type="button"
              className="w-full h-44 grid place-items-center rounded bg-soft text-xs text-mid"
              onClick={() => setViewerOpen(true)}
            >
              Open receipt
            </button>
          ) : viewerOpen ? (
            <ReceiptViewer src={kind.startsWith("image/") ? fileUrl : images.full} onClose={() => setViewerOpen(false)} />
          ) : (
            <button
              type="button"
              className="w-full text-left"
              onClick={() => setViewerOpen(true)}
              aria-label={`Open full receipt ${row.id}`}
            >
              <img
                src={images.thumbnail}
                alt="Receipt"
                className="w-full h-44 object-contain rounded bg-soft"
                onError={() => setImageFailed(true)}
              />
            </button>
          )}
          {!viewerOpen && (
            <p className="text-[10px] text-mid mt-1">Click to open the full receipt</p>
          )}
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
          {row.source === "email" && (
            <div className="sm:col-span-2 text-xs text-mid space-y-1">
              <p>From {row.email_from || "unknown sender"}</p>
              <p>Subject {row.email_subject || "No subject"}</p>
              <p>Received {receivedLabel(row.email_received_at) || "unknown time"}</p>
              <ul>
                {(row.files ?? []).map((file) => (
                  <li key={file.id}>{file.filename || file.kind}</li>
                ))}
              </ul>
            </div>
          )}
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
          <div className="sm:col-span-2">
            <PurposeChoice
              name={`receipt-purpose-${row.id}`}
              purpose={purpose}
              paying={
                row.linked_transaction_id != null
                  ? row.paying
                  : payingSideOfReceipt({
                      linked: false,
                      paymentKind: payment,
                      accountScope: scope,
                    })
              }
              disabled={savePurpose.isPending}
              onChange={(next) => {
                setPurpose(next);
                savePurpose.mutate(next);
              }}
            />
          </div>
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
            {row.source === "email" && (
              <button
                className="btn-ghost text-sm"
                type="button"
                disabled={dismiss.isPending}
                onClick={() => dismiss.mutate()}
              >
                Not a receipt
              </button>
            )}
            {row.linked_transaction_id != null && (
              <span className="text-xs text-mid">
                Linked to transaction #{row.linked_transaction_id}
              </span>
            )}
          </div>
          {note && <p className="sm:col-span-2 text-sm">{note}</p>}
          {savePurpose.isError && (
            <p className="sm:col-span-2 text-xs text-orange">Could not save the purpose.</p>
          )}
          {save.isError && (
            <p className="sm:col-span-2 text-xs text-orange">{errorText(save.error)}</p>
          )}
          {unlink.isError && (
            <p className="sm:col-span-2 text-xs text-orange">{errorText(unlink.error)}</p>
          )}
          {dismiss.isError && (
            <p className="sm:col-span-2 text-xs text-orange">{errorText(dismiss.error)}</p>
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
