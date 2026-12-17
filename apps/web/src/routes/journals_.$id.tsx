import { createFileRoute, Link } from "@tanstack/react-router";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { api, type ApiError } from "@/lib/api";
import { formatMoney } from "@/lib/format";

export const Route = createFileRoute("/journals_/$id")({
  component: JournalPage,
});

interface Line {
  line_no: number;
  category_id: number;
  category_name: string;
  debit_pence: number;
  credit_pence: number;
  memo: string | null;
}

interface Journal {
  id: number;
  display_id: string;
  journal_date: string;
  narration: string;
  status: string;
  source: string;
  prepared_by: string | null;
  prepared_at_london: string | null;
  reverses_display_id: string | null;
  reversed_by_journal_id: number | null;
  document_display_id: string | null;
  document_id: number | null;
  status_reason: string | null;
  lines: Line[];
  can_withdraw: boolean;
  can_reject: boolean;
  can_approve: boolean;
  can_reverse: boolean;
}

function JournalPage() {
  const { id } = Route.useParams();
  const qc = useQueryClient();
  const journal = useQuery({
    queryKey: ["journal", id],
    queryFn: () => api.get<Journal>(`/api/journals/${id}`),
  });
  const [reason, setReason] = useState("");
  const [code, setCode] = useState("");
  const [error, setError] = useState("");
  const data = journal.data;

  function refresh() {
    setError("");
    setCode("");
    setReason("");
    qc.invalidateQueries({ queryKey: ["journal", id] });
    qc.invalidateQueries({ queryKey: ["journals"] });
    qc.invalidateQueries({ queryKey: ["documents-waiting"] });
    qc.invalidateQueries({ queryKey: ["director-loan"] });
    qc.invalidateQueries({ queryKey: ["journal-reports"] });
  }

  const act = useMutation({
    mutationFn: (action: { path: string; body?: unknown }) =>
      api.post(action.path, action.body),
    onSuccess: refresh,
    onError: (err: ApiError) => setError(err.message || "could not update"),
  });

  const copy = useMutation({
    mutationFn: () => {
      if (!data) throw { status: 400, message: "not found" } satisfies ApiError;
      return api.post("/api/journals", {
        journal_date: data.journal_date,
        narration: data.narration,
        revises_journal_id: data.id,
        lines: data.lines.map((line) => ({
          category_id: line.category_id,
          debit_pence: line.debit_pence,
          credit_pence: line.credit_pence,
          memo: line.memo,
        })),
      });
    },
    onSuccess: refresh,
    onError: (err: ApiError) => setError(err.message || "could not copy"),
  });

  return (
    <div className="p-8 md:p-12 space-y-8 max-w-4xl">
      <Link to="/journals" className="text-sm text-mid">
        Journals
      </Link>
      {journal.isError && <p className="text-sm text-danger">Could not load this journal.</p>}
      {data && (
        <>
          <header>
            <p className="text-xs uppercase tracking-widest text-mid mb-2">{data.display_id}</p>
            <h1 className="text-4xl">{data.narration}</h1>
            <p className="text-sm text-mid mt-2">
              {data.journal_date} · {data.status} · {data.prepared_by}
              {data.prepared_at_london ? ` · ${data.prepared_at_london}` : ""}
            </p>
            {data.status_reason && (
              <p className="text-sm mt-2">Reason: {data.status_reason}</p>
            )}
            {data.reverses_display_id && (
              <p className="text-sm mt-2">Reverses {data.reverses_display_id}</p>
            )}
            {data.document_id && (
              <p className="text-sm mt-2">
                <Link to="/documents/$id" params={{ id: String(data.document_id) }}>
                  {data.document_display_id}
                </Link>
              </p>
            )}
          </header>

          <table className="w-full text-sm card">
            <thead className="text-left text-mid">
              <tr>
                <th className="p-3">Category</th>
                <th className="p-3">Debit</th>
                <th className="p-3">Credit</th>
                <th className="p-3">Memo</th>
              </tr>
            </thead>
            <tbody>
              {data.lines.map((line) => (
                <tr key={line.line_no} className="border-t border-thin">
                  <td className="p-3">{line.category_name}</td>
                  <td className="p-3">{line.debit_pence ? formatMoney(line.debit_pence) : ""}</td>
                  <td className="p-3">{line.credit_pence ? formatMoney(line.credit_pence) : ""}</td>
                  <td className="p-3">{line.memo}</td>
                </tr>
              ))}
            </tbody>
          </table>

          <div className="flex flex-wrap gap-3 items-end">
            {data.can_withdraw && (
              <button
                className="btn-ghost text-sm"
                type="button"
                onClick={() => act.mutate({ path: `/api/journals/${id}/withdraw` })}
              >
                Withdraw
              </button>
            )}
            {data.can_reverse && (
              <button
                className="btn-ghost text-sm"
                type="button"
                onClick={() => act.mutate({ path: `/api/journals/${id}/reverse` })}
              >
                Reverse
              </button>
            )}
            {data.status === "rejected" && (
              <button className="btn-ghost text-sm" type="button" onClick={() => copy.mutate()}>
                Copy into a new journal
              </button>
            )}
            {data.can_reject && (
              <form
                className="flex gap-2 items-end"
                onSubmit={(event) => {
                  event.preventDefault();
                  act.mutate({ path: `/api/journals/${id}/reject`, body: { reason } });
                }}
              >
                <label className="text-sm text-mid">
                  Reason
                  <input
                    className="input mt-1"
                    value={reason}
                    onChange={(event) => setReason(event.target.value)}
                    required
                  />
                </label>
                <button className="btn-ghost text-sm" type="submit">
                  Reject
                </button>
              </form>
            )}
            {data.can_approve && (
              <form
                className="flex gap-2 items-end"
                onSubmit={(event) => {
                  event.preventDefault();
                  act.mutate({ path: `/api/journals/${id}/approve`, body: { code } });
                }}
              >
                <label className="text-sm text-mid">
                  One-time code
                  <input
                    className="input mt-1"
                    inputMode="numeric"
                    autoComplete="one-time-code"
                    value={code}
                    onChange={(event) => setCode(event.target.value)}
                    required
                  />
                </label>
                <button className="btn-primary text-sm" type="submit">
                  Approve
                </button>
              </form>
            )}
          </div>
          {error && <p className="text-sm text-danger">{error}</p>}
          {data.reversed_by_journal_id && (
            <p className="text-sm">
              Reversed by{" "}
              <Link to="/journals/$id" params={{ id: String(data.reversed_by_journal_id) }}>
                the reversing journal
              </Link>
            </p>
          )}
        </>
      )}
    </div>
  );
}
