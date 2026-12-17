import { createFileRoute, Link } from "@tanstack/react-router";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState, type Dispatch, type SetStateAction } from "react";
import { api, type ApiError } from "@/lib/api";

export const Route = createFileRoute("/journals")({
  component: JournalsPage,
});

interface Category {
  id: number;
  name: string;
}

interface Summary {
  id: number;
  display_id: string;
  journal_date: string;
  narration: string;
  status: string;
  source: string;
  prepared_by: string | null;
}

interface LineDraft {
  category_id: string;
  debit: string;
  credit: string;
  memo: string;
}

function emptyLine(): LineDraft {
  return { category_id: "", debit: "", credit: "", memo: "" };
}

function toPence(raw: string): number | null {
  const text = raw.trim();
  if (!text) return null;
  if (!/^\d+(\.\d{1,2})?$/.test(text)) return null;
  const [whole, frac = ""] = text.split(".");
  return Number(whole) * 100 + Number(frac.padEnd(2, "0"));
}

function JournalsPage() {
  const qc = useQueryClient();
  const journals = useQuery({
    queryKey: ["journals"],
    queryFn: () => api.get<{ journals: Summary[] }>("/api/journals"),
  });
  const categories = useQuery({
    queryKey: ["journal-categories"],
    queryFn: () => api.get<{ categories: Category[] }>("/api/journals/categories"),
  });
  const documents = useQuery({
    queryKey: ["documents"],
    queryFn: () =>
      api.get<{ documents: { id: number; display_id: string; description: string | null }[] }>(
        "/api/documents",
      ),
  });
  const [date, setDate] = useState("");
  const [narration, setNarration] = useState("");
  const [documentId, setDocumentId] = useState("");
  const [backpost, setBackpost] = useState(false);
  const [lines, setLines] = useState<LineDraft[]>([emptyLine(), emptyLine()]);
  const [error, setError] = useState("");

  const propose = useMutation({
    mutationFn: () => {
      const body = {
        journal_date: date,
        narration,
        document_id: documentId ? Number(documentId) : null,
        source: backpost ? "backpost" : "manual",
        lines: lines.map((line) => {
          const debit = toPence(line.debit);
          const credit = toPence(line.credit);
          return {
            category_id: Number(line.category_id),
            debit_pence: debit ?? 0,
            credit_pence: credit ?? 0,
            memo: line.memo || null,
          };
        }),
      };
      const debit = body.lines.reduce((sum, line) => sum + line.debit_pence, 0);
      const credit = body.lines.reduce((sum, line) => sum + line.credit_pence, 0);
      if (body.lines.length < 2 || debit !== credit || debit === 0) {
        throw { status: 400, message: "debits must equal credits" } satisfies ApiError;
      }
      if (body.lines.some((line) => !line.category_id || (line.debit_pence > 0) === (line.credit_pence > 0))) {
        throw {
          status: 400,
          message: "each line is a debit or a credit, not both",
        } satisfies ApiError;
      }
      return api.post("/api/journals", body);
    },
    onSuccess: () => {
      setError("");
      setNarration("");
      setDocumentId("");
      setLines([emptyLine(), emptyLine()]);
      qc.invalidateQueries({ queryKey: ["journals"] });
      qc.invalidateQueries({ queryKey: ["documents-waiting"] });
    },
    onError: (err: ApiError) => setError(err.message || "could not propose"),
  });

  return (
    <div className="p-8 md:p-12 space-y-8">
      <header className="flex items-end justify-between gap-4">
        <div>
          <p className="text-xs uppercase tracking-widest text-mid mb-2">Journals</p>
          <h1 className="text-4xl">Propose a journal</h1>
        </div>
        <Link to="/director-loan" className="btn-ghost text-sm">
          Director Loan
        </Link>
      </header>

      <form
        className="card p-6 space-y-4"
        onSubmit={(event) => {
          event.preventDefault();
          setError("");
          propose.mutate();
        }}
      >
        <div className="grid gap-4 md:grid-cols-2">
          <label className="text-sm text-mid">
            Date
            <input
              className="input mt-1"
              type="date"
              value={date}
              onChange={(event) => setDate(event.target.value)}
              required
            />
          </label>
          <label className="text-sm text-mid">
            Narration
            <input
              className="input mt-1"
              value={narration}
              onChange={(event) => setNarration(event.target.value)}
              required
            />
          </label>
          <label className="text-sm text-mid md:col-span-2">
            Linked document
            <select
              className="input mt-1"
              value={documentId}
              onChange={(event) => setDocumentId(event.target.value)}
            >
              <option value="">None</option>
              {(documents.data?.documents ?? []).map((doc) => (
                <option key={doc.id} value={doc.id}>
                  {doc.display_id}
                  {doc.description ? ` — ${doc.description}` : ""}
                </option>
              ))}
            </select>
          </label>
          <label className="text-sm text-mid md:col-span-2 flex items-center gap-2">
            <input
              type="checkbox"
              checked={backpost}
              onChange={(event) => setBackpost(event.target.checked)}
            />
            Back-post for a document signed outside Tally
          </label>
        </div>

        <div className="space-y-3">
          {lines.map((line, index) => (
            <div key={index} className="grid gap-3 md:grid-cols-4">
              <label className="text-sm text-mid md:col-span-2">
                Category
                <select
                  className="input mt-1"
                  value={line.category_id}
                  onChange={(event) => updateLine(setLines, index, { category_id: event.target.value })}
                  required
                >
                  <option value="">Business category</option>
                  {(categories.data?.categories ?? []).map((category) => (
                    <option key={category.id} value={category.id}>
                      {category.name}
                    </option>
                  ))}
                </select>
              </label>
              <label className="text-sm text-mid">
                Debit (£)
                <input
                  className="input mt-1"
                  inputMode="decimal"
                  value={line.debit}
                  onChange={(event) => updateLine(setLines, index, { debit: event.target.value })}
                />
              </label>
              <label className="text-sm text-mid">
                Credit (£)
                <input
                  className="input mt-1"
                  inputMode="decimal"
                  value={line.credit}
                  onChange={(event) => updateLine(setLines, index, { credit: event.target.value })}
                />
              </label>
            </div>
          ))}
        </div>

        <div className="flex flex-wrap items-center gap-4">
          <button
            className="btn-ghost text-sm"
            type="button"
            onClick={() => setLines((current) => [...current, emptyLine()])}
          >
            Add line
          </button>
          <button className="btn-primary" type="submit" disabled={propose.isPending}>
            {propose.isPending ? "Proposing…" : "Propose"}
          </button>
          {error && <p className="text-sm text-danger">{error}</p>}
        </div>
      </form>

      <div className="card overflow-x-auto">
        <table className="w-full text-sm">
          <thead className="text-left text-mid">
            <tr>
              <th className="p-3">Journal</th>
              <th className="p-3">Date</th>
              <th className="p-3">Narration</th>
              <th className="p-3">Prepared by</th>
              <th className="p-3">Status</th>
            </tr>
          </thead>
          <tbody>
            {(journals.data?.journals ?? []).map((journal) => (
              <tr key={journal.id} className="border-t border-thin">
                <td className="p-3">
                  <Link to="/journals/$id" params={{ id: String(journal.id) }} className="font-semibold">
                    {journal.display_id}
                  </Link>
                </td>
                <td className="p-3">{journal.journal_date}</td>
                <td className="p-3">{journal.narration}</td>
                <td className="p-3">{journal.prepared_by}</td>
                <td className="p-3">{journal.status}</td>
              </tr>
            ))}
            {journals.data?.journals.length === 0 && (
              <tr>
                <td className="p-3 text-mid" colSpan={5}>
                  No journals yet.
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
    </div>
  );
}

function updateLine(
  setLines: Dispatch<SetStateAction<LineDraft[]>>,
  index: number,
  patch: Partial<LineDraft>,
) {
  setLines((current) => current.map((line, i) => (i === index ? { ...line, ...patch } : line)));
}
