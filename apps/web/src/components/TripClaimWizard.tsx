import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useMemo, useState } from "react";
import { PurposeChoice } from "@/components/PurposeChoice";
import type { PayingSide } from "@/lib/claims";
import { AddManualExpense } from "@/components/ManualExpenseForm";
import { api } from "@/lib/api";
import { formatMoney } from "@/lib/format";

interface ClientRow {
  id: number;
  name: string;
  short_code: string | null;
  active: boolean;
}

interface Candidate {
  kind: string;
  id: number;
  date: string | null;
  merchant: string;
  description: string;
  amount_cents: number;
  currency: string;
  account_id: number | null;
  account: string;
  evidence: { badge: string; link: string };
  claim_flags: string[];
  purpose: string | null;
  paying: PayingSide;
  claim_summary: string;
  selectable: boolean;
  reason: string | null;
  group: string;
  outside_window: boolean;
}

interface CandidateList {
  items: Candidate[];
  totals: { currency: string; amount_cents: number; amount: string }[];
  window_start: string;
}

interface PackLine {
  source_kind: string;
  source_id: number;
  amount: string;
  date: string;
  supplier: string;
  category: string;
  receipt_link: string;
}

interface TripPack {
  id: string;
  label: string | null;
  status: string;
  client_name: string | null;
  trip_start: string | null;
  trip_end: string | null;
  total: string;
  lines: PackLine[];
}

function keyOf(item: { kind: string; id: number }) {
  return `${item.kind}:${item.id}`;
}

function groupLabel(group: string) {
  if (group === "undated") return "Undated, maybe this trip";
  if (group === "search") return "Added by search";
  return group;
}

export function TripClaimWizard() {
  const qc = useQueryClient();
  const [open, setOpen] = useState(false);
  const [step, setStep] = useState(1);
  const [clientId, setClientId] = useState<number | null>(null);
  const [newName, setNewName] = useState("");
  const [newCode, setNewCode] = useState("");
  const [from, setFrom] = useState("");
  const [to, setTo] = useState("");
  const [beforeDays, setBeforeDays] = useState("0");
  const [label, setLabel] = useState("");
  const [search, setSearch] = useState("");
  const [accountId, setAccountId] = useState<number | "all">("all");
  const [picked, setPicked] = useState<Record<string, Candidate>>({});
  const [pack, setPack] = useState<TripPack | null>(null);
  const [error, setError] = useState("");

  const clients = useQuery({
    queryKey: ["claim-clients"],
    queryFn: () => api.get<{ clients: ClientRow[] }>("/api/claim-clients"),
    enabled: open,
  });

  const days = Number(beforeDays || "0");
  const list = useQuery({
    queryKey: ["trip-candidates", from, to, days, clientId, pack?.id ?? ""],
    queryFn: () => {
      const params = new URLSearchParams({
        from,
        to,
        before_days: String(Number.isFinite(days) ? days : 0),
      });
      if (clientId != null) params.set("client_id", String(clientId));
      if (pack?.id) params.set("pack_id", pack.id);
      return api.get<CandidateList>(`/api/claims/trip-candidates?${params.toString()}`);
    },
    enabled: open && step >= 3 && from !== "" && to !== "" && clientId != null,
  });

  const addClient = useMutation({
    mutationFn: () =>
      api.post<{ client: ClientRow }>("/api/claim-clients", {
        name: newName,
        short_code: newCode,
        active: true,
      }),
    onSuccess: (result) => {
      setClientId(result.client.id);
      setNewName("");
      setNewCode("");
      setError("");
      qc.invalidateQueries({ queryKey: ["claim-clients"] });
    },
    onError: (err: { message?: string }) => setError(err.message || "Could not add that client"),
  });

  const savePack = useMutation({
    mutationFn: () => {
      const items = Object.values(picked)
        .filter((item) => item.selectable)
        .map((item) => ({ kind: item.kind, id: item.id }));
      if (pack) {
        return api.put<{ pack: TripPack }>(`/api/claim-packs/${encodeURIComponent(pack.id)}`, {
          label,
          items,
        });
      }
      return api.post<{ pack: TripPack }>("/api/claim-packs/trip", {
        client_id: clientId,
        trip_start: from,
        trip_end: to,
        label,
        items,
      });
    },
    onSuccess: (result) => {
      setPack(result.pack);
      setStep(5);
      setError("");
      qc.invalidateQueries({ queryKey: ["claim-packs"] });
    },
    onError: (err: { message?: string }) => setError(err.message || "Could not save the trip"),
  });

  const finalise = useMutation({
    mutationFn: () =>
      api.post<{ pack: TripPack }>(`/api/claim-packs/${encodeURIComponent(pack?.id ?? "")}/finalise`),
    onSuccess: (result) => {
      setPack(result.pack);
      setError("");
      qc.invalidateQueries({ queryKey: ["claim-packs"] });
    },
    onError: (err: { message?: string }) => setError(err.message || "Could not finalise"),
  });

  const savePurpose = useMutation({
    mutationFn: ({ item, purpose }: { item: Candidate; purpose: string | null }) => {
      const path =
        item.kind === "transaction"
          ? `/api/transactions/${item.id}`
          : `/api/pending-receipts/${item.id}`;
      return api.patch(path, { purpose, set_purpose: true });
    },
    onSuccess: (_result, { item, purpose }) => {
      const next = { ...item, purpose };
      setPicked((current) => {
        const key = keyOf(item);
        if (!current[key]) return current;
        return { ...current, [key]: next };
      });
      qc.setQueryData(
        ["trip-candidates", from, to, days, clientId, pack?.id ?? ""],
        (current: CandidateList | undefined) => {
          if (!current) return current;
          return {
            ...current,
            items: current.items.map((row) => (keyOf(row) === keyOf(item) ? { ...row, purpose } : row)),
          };
        },
      );
    },
  });

  const removeDraft = useMutation({
    mutationFn: () => api.delete(`/api/claim-packs/${encodeURIComponent(pack?.id ?? "")}`),
    onSuccess: () => {
      setPack(null);
      setPicked({});
      setStep(1);
      setOpen(false);
      qc.invalidateQueries({ queryKey: ["claim-packs"] });
    },
    onError: (err: { message?: string }) => setError(err.message || "Could not delete the draft"),
  });

  const items = list.data?.items ?? [];
  const accounts = useMemo(() => {
    const seen = new Map<number, string>();
    for (const item of items) {
      if (item.account_id != null && item.account) seen.set(item.account_id, item.account);
    }
    return [...seen.entries()];
  }, [items]);

  const visible = items.filter((item) => accountId === "all" || item.account_id === accountId);
  const groups = new Map<string, Candidate[]>();
  for (const item of visible) {
    const rows = groups.get(item.group) ?? [];
    rows.push(item);
    groups.set(item.group, rows);
  }

  const running = new Map<string, number>();
  for (const item of Object.values(picked)) {
    if (!item.selectable) continue;
    running.set(item.currency, (running.get(item.currency) ?? 0) + item.amount_cents);
  }

  function toggle(item: Candidate) {
    if (!item.selectable) return;
    setPicked((current) => {
      const next = { ...current };
      const key = keyOf(item);
      if (next[key]) delete next[key];
      else next[key] = item;
      return next;
    });
  }

  async function runSearch() {
    const params = new URLSearchParams({
      from,
      to,
      before_days: String(Number.isFinite(days) ? days : 0),
      q: search,
    });
    if (clientId != null) params.set("client_id", String(clientId));
    if (pack?.id) params.set("pack_id", pack.id);
    try {
      const found = await api.get<CandidateList>(`/api/claims/trip-candidates?${params.toString()}`);
      const extras = found.items.filter((item) => item.outside_window || item.group === "search");
      if (extras.length === 0) {
        setError("Nothing else matched that search.");
        return;
      }
      qc.setQueryData(
        ["trip-candidates", from, to, days, clientId, pack?.id ?? ""],
        (current: CandidateList | undefined) => {
          const have = new Set((current?.items ?? items).map(keyOf));
          const merged = [...(current?.items ?? items)];
          for (const extra of extras) {
            if (!have.has(keyOf(extra))) merged.push(extra);
          }
          return { ...(current ?? found), items: merged };
        },
      );
      setError("");
      setStep(3);
    } catch (err) {
      setError((err as { message?: string }).message || "Search failed");
    }
  }

  if (!open) {
    return (
      <button type="button" className="btn-cta mb-4" onClick={() => setOpen(true)}>
        New trip claim
      </button>
    );
  }

  return (
    <section className="card p-4 mb-6">
      <div className="flex flex-wrap items-baseline justify-between gap-2 mb-4">
        <h2 className="text-lg font-extrabold">New trip claim</h2>
        <p className="text-xs text-mid">Step {step} of 5</p>
      </div>

      {step === 1 && (
        <div className="space-y-3">
          <p className="text-sm text-mid">Pick a client, or add one.</p>
          <ul className="space-y-2">
            {(clients.data?.clients ?? [])
              .filter((client) => client.active)
              .map((client) => (
                <li key={client.id}>
                  <label className="flex items-center gap-2 text-sm">
                    <input
                      type="radio"
                      name="trip-client"
                      checked={clientId === client.id}
                      onChange={() => setClientId(client.id)}
                    />
                    {client.name}
                    {client.short_code && <span className="text-mid">{client.short_code}</span>}
                  </label>
                </li>
              ))}
          </ul>
          <div className="grid gap-2 sm:grid-cols-2">
            <input className="input" placeholder="New client name" value={newName} onChange={(event) => setNewName(event.target.value)} />
            <input className="input" placeholder="Short code" value={newCode} onChange={(event) => setNewCode(event.target.value)} />
          </div>
          <button type="button" className="btn-secondary text-sm" disabled={!newName.trim() || addClient.isPending} onClick={() => addClient.mutate()}>
            Add client
          </button>
          <div>
            <button type="button" className="btn-cta" disabled={clientId == null} onClick={() => setStep(2)}>
              Next
            </button>
          </div>
        </div>
      )}

      {step === 2 && (
        <div className="grid gap-3 sm:grid-cols-2">
          <label className="text-xs text-mid">
            Trip start
            <input className="input mt-1" type="date" value={from} onChange={(event) => setFrom(event.target.value)} />
          </label>
          <label className="text-xs text-mid">
            Trip end
            <input className="input mt-1" type="date" value={to} onChange={(event) => setTo(event.target.value)} />
          </label>
          <label className="text-xs text-mid">
            Label
            <input className="input mt-1" value={label} onChange={(event) => setLabel(event.target.value)} placeholder="Optional trip name" />
          </label>
          <label className="text-xs text-mid">
            Include N days before
            <input className="input mt-1" inputMode="numeric" value={beforeDays} onChange={(event) => setBeforeDays(event.target.value)} />
          </label>
          <div className="sm:col-span-2 flex gap-2">
            <button type="button" className="btn-secondary text-sm" onClick={() => setStep(1)}>Back</button>
            <button
              type="button"
              className="btn-cta"
              disabled={!from || !to || from > to}
              onClick={() => {
                setError("");
                setStep(3);
              }}
            >
              Show items
            </button>
          </div>
        </div>
      )}

      {(step === 3 || step === 4) && (
        <div>
          <p className="text-sm text-mid mb-3">
            {list.data ? `Window starts ${list.data.window_start}.` : "Loading the window."}
          </p>
          <div className="flex flex-wrap gap-2 mb-3">
            <select className="input w-auto" value={accountId} onChange={(event) => setAccountId(event.target.value === "all" ? "all" : Number(event.target.value))}>
              <option value="all">All accounts</option>
              {accounts.map(([id, name]) => (
                <option key={id} value={id}>{name}</option>
              ))}
            </select>
            <p className="text-sm self-center">
              {Array.from(running.entries()).map(([currency, cents]) => (
                <span key={currency} className="mr-3">{formatMoney(cents, currency)}</span>
              ))}
            </p>
          </div>
          {step === 4 && (
            <div className="flex flex-wrap gap-2 mb-4">
              <input className="input max-w-sm" placeholder="Date, amount or merchant" value={search} onChange={(event) => setSearch(event.target.value)} />
              <button type="button" className="btn-secondary text-sm" disabled={!search.trim()} onClick={() => void runSearch()}>
                Add matching item
              </button>
            </div>
          )}
          <AddManualExpense className="mb-4" onSaved={() => qc.invalidateQueries({ queryKey: ["trip-candidates"] })} />
          {Array.from(groups.entries()).map(([group, rows]) => (
            <div key={group} className="mb-4">
              <h3 className="text-sm font-semibold mb-2">{groupLabel(group)}</h3>
              <ul className="space-y-2">
                {rows.map((item) => {
                  const selected = Boolean(picked[keyOf(item)]);
                  return (
                    <li key={keyOf(item)} className="flex gap-3 items-start text-sm" style={{ opacity: item.selectable ? 1 : 0.55 }}>
                      <input type="checkbox" disabled={!item.selectable} checked={selected} onChange={() => toggle(item)} />
                      <div>
                        <p>
                          {item.merchant || item.description || `${item.kind} ${item.id}`}
                          <span className="mono ml-2">{formatMoney(item.amount_cents, item.currency)}</span>
                          {item.date && <span className="text-mid ml-2">{item.date}</span>}
                        </p>
                        <p className="text-xs text-mid">
                          {item.account && <span className="mr-2">{item.account}</span>}
                          <span className="pill-grey">{item.evidence.badge}</span>
                          {item.evidence.link && <span className="mono ml-2">{item.evidence.link}</span>}
                        </p>
                        {item.reason && <p className="text-xs text-mid">{item.reason}</p>}
                        <div className="mt-2">
                          <PurposeChoice
                            name={`trip-purpose-${item.kind}-${item.id}`}
                            purpose={item.purpose}
                            paying={item.paying}
                            disabled={savePurpose.isPending}
                            onChange={(purpose) => savePurpose.mutate({ item, purpose })}
                          />
                        </div>
                      </div>
                    </li>
                  );
                })}
              </ul>
            </div>
          ))}
          <div className="flex flex-wrap gap-2 mt-3">
            <button type="button" className="btn-secondary text-sm" onClick={() => setStep(step === 4 ? 3 : 2)}>Back</button>
            {step === 3 && (
              <button type="button" className="btn-secondary text-sm" onClick={() => setStep(4)}>Add an item from outside the window</button>
            )}
            <button
              type="button"
              className="btn-cta"
              disabled={savePack.isPending || Object.values(picked).every((item) => !item.selectable)}
              onClick={() => savePack.mutate()}
            >
              {pack ? "Update draft" : "Create draft"}
            </button>
          </div>
        </div>
      )}

      {step === 5 && pack && (
        <div>
          <p className="text-sm mb-2">
            {pack.client_name} · {pack.trip_start} to {pack.trip_end}
            {pack.label ? ` · ${pack.label}` : ""} · {pack.status}
          </p>
          <p className="font-semibold mb-3">{pack.total}</p>
          <ul className="text-sm space-y-1 mb-4">
            {pack.lines.map((line) => (
              <li key={`${line.source_kind}-${line.source_id}`}>
                {line.date} {line.supplier} {line.amount}
                <span className="text-mid ml-2">{line.receipt_link}</span>
              </li>
            ))}
          </ul>
          <AddManualExpense className="mb-4" onSaved={() => qc.invalidateQueries({ queryKey: ["trip-candidates"] })} />
          <div className="flex flex-wrap gap-3 text-sm">
            {pack.status === "draft" && (
              <>
                <button type="button" className="btn-secondary text-sm" onClick={() => setStep(3)}>Edit items</button>
                <button type="button" className="btn-cta" disabled={finalise.isPending} onClick={() => finalise.mutate()}>Finalise</button>
                <button type="button" className="btn-secondary text-sm" disabled={removeDraft.isPending} onClick={() => removeDraft.mutate()}>Delete draft</button>
              </>
            )}
            <a className="underline" href={`/api/claim-packs/${encodeURIComponent(pack.id)}?format=csv`}>CSV</a>
            <a className="underline" href={`/api/claim-packs/${encodeURIComponent(pack.id)}?format=md`}>Markdown</a>
            <a className="underline" href={`/api/claim-packs/${encodeURIComponent(pack.id)}/evidence.zip`}>Evidence zip</a>
          </div>
        </div>
      )}

      {error && <p className="text-sm text-orange mt-3">{error.slice(0, 300)}</p>}
    </section>
  );
}
