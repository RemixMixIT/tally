import { createFileRoute, Link } from "@tanstack/react-router";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { api, type ApiError } from "@/lib/api";

export const Route = createFileRoute("/documents")({
  component: DocumentsPage,
});

interface TypeRow {
  id: number;
  name: string;
  code: string;
  folder_rule: string;
  proposes_journal: boolean;
}

interface PackRow {
  id: number;
  document_date: string;
  short_description: string;
  label: string;
}

interface Summary {
  id: number;
  display_id: string;
  status: string;
  type_name: string | null;
  description: string | null;
  original_filename: string | null;
  document_date: string | null;
  uploaded_by: string | null;
  uploaded_at_london: string | null;
  sha256: string | null;
  version_id: number | null;
  dividend_pack_id: number | null;
  filing_status: string | null;
  filing_flag: string | null;
}

const SETTLEMENTS = [
  "Credited to director's loan",
  "Paid in cash from Tide",
];

function DocumentsPage() {
  const qc = useQueryClient();
  const documents = useQuery({
    queryKey: ["documents"],
    queryFn: () =>
      api.get<{ documents: Summary[]; can_approve: boolean }>("/api/documents"),
  });
  const types = useQuery({
    queryKey: ["document-types"],
    queryFn: () => api.get<{ types: TypeRow[] }>("/api/documents/types"),
  });
  const packs = useQuery({
    queryKey: ["document-packs"],
    queryFn: () => api.get<{ packs: PackRow[] }>("/api/documents/packs"),
  });
  const [typeId, setTypeId] = useState("");
  const [description, setDescription] = useState("");
  const [documentDate, setDocumentDate] = useState("");
  const [packId, setPackId] = useState("");
  const [packDescription, setPackDescription] = useState("");
  const [amount, setAmount] = useState("");
  const [settlement, setSettlement] = useState(SETTLEMENTS[0]);
  const [file, setFile] = useState<File | null>(null);
  const [replaces, setReplaces] = useState("");
  const [error, setError] = useState("");

  const chosen = types.data?.types.find((t) => String(t.id) === typeId);

  const upload = useMutation({
    mutationFn: async () => {
      const body = new FormData();
      if (!file) throw { status: 400, message: "pdf only" } satisfies ApiError;
      body.set("file", file);
      body.set("type_id", typeId);
      body.set("description", description);
      body.set("document_date", documentDate);
      if (packId) body.set("dividend_pack_id", packId);
      if (packDescription) body.set("pack_description", packDescription);
      if (chosen?.proposes_journal) {
        body.set("dividend_amount", amount);
        body.set("settlement_method", settlement);
      }
      if (replaces) body.set("replaces_document_id", replaces);
      return api.postForm("/api/documents", body);
    },
    onSuccess: () => {
      setError("");
      setDescription("");
      setPackDescription("");
      setAmount("");
      setFile(null);
      qc.invalidateQueries({ queryKey: ["documents"] });
      qc.invalidateQueries({ queryKey: ["documents-waiting"] });
      qc.invalidateQueries({ queryKey: ["document-packs"] });
    },
    onError: (err: ApiError) => setError(err.message || "upload failed"),
  });

  return (
    <div className="p-8 md:p-12 space-y-8">
      <header className="flex items-end justify-between gap-4">
        <div>
          <p className="text-xs uppercase tracking-widest text-mid mb-2">Documents</p>
          <h1 className="text-4xl">Upload and review</h1>
        </div>
        <Link to="/documents/types" className="btn-ghost text-sm">
          Types
        </Link>
      </header>

      <form
        className="card p-6 grid gap-4 md:grid-cols-2"
        onSubmit={(event) => {
          event.preventDefault();
          setError("");
          upload.mutate();
        }}
      >
        <label className="text-sm text-mid">
          File
          <input
            className="input mt-1"
            type="file"
            accept="application/pdf,.pdf"
            onChange={(event) => setFile(event.target.files?.[0] ?? null)}
          />
        </label>
        <label className="text-sm text-mid">
          Type
          <select
            className="input mt-1"
            value={typeId}
            onChange={(event) => setTypeId(event.target.value)}
            required
          >
            <option value="">Choose a type</option>
            {(types.data?.types ?? []).map((type) => (
              <option key={type.id} value={type.id}>
                {type.name}
              </option>
            ))}
          </select>
        </label>
        <label className="text-sm text-mid">
          Description
          <input
            className="input mt-1"
            value={description}
            onChange={(event) => setDescription(event.target.value)}
            required
          />
        </label>
        <label className="text-sm text-mid">
          Document date
          <input
            className="input mt-1"
            type="date"
            value={documentDate}
            onChange={(event) => setDocumentDate(event.target.value)}
            required
          />
        </label>
        <label className="text-sm text-mid">
          Dividend pack
          <select
            className="input mt-1"
            value={packId}
            onChange={(event) => setPackId(event.target.value)}
          >
            <option value="">None, or create one below</option>
            {(packs.data?.packs ?? []).map((pack) => (
              <option key={pack.id} value={pack.id}>
                {pack.label}
              </option>
            ))}
          </select>
        </label>
        <label className="text-sm text-mid">
          New pack description
          <input
            className="input mt-1"
            value={packDescription}
            onChange={(event) => setPackDescription(event.target.value)}
          />
        </label>
        <label className="text-sm text-mid md:col-span-2">
          Replaces
          <select className="input mt-1" value={replaces} onChange={(event) => setReplaces(event.target.value)}>
            <option value="">Nothing</option>
            {(documents.data?.documents ?? []).map((doc) => (
              <option key={doc.id} value={doc.id}>
                {doc.display_id}
                {doc.description ? ` — ${doc.description}` : ""}
              </option>
            ))}
          </select>
        </label>
        {chosen?.proposes_journal && (
          <>
            <label className="text-sm text-mid">
              Amount (£)
              <input
                className="input mt-1"
                inputMode="decimal"
                value={amount}
                onChange={(event) => setAmount(event.target.value)}
                required
              />
            </label>
            <label className="text-sm text-mid">
              Settlement
              <select
                className="input mt-1"
                value={settlement}
                onChange={(event) => setSettlement(event.target.value)}
              >
                {SETTLEMENTS.map((item) => (
                  <option key={item} value={item}>
                    {item}
                  </option>
                ))}
              </select>
            </label>
          </>
        )}
        <div className="md:col-span-2 flex items-center gap-4">
          <button className="btn-primary" type="submit" disabled={upload.isPending}>
            {upload.isPending ? "Uploading…" : "Upload"}
          </button>
          {error && <p className="text-sm text-danger">{error}</p>}
        </div>
      </form>

      {documents.data?.can_approve && (
        <RegisterSigned
          types={types.data?.types ?? []}
          packs={packs.data?.packs ?? []}
          onDone={() => {
            qc.invalidateQueries({ queryKey: ["documents"] });
            qc.invalidateQueries({ queryKey: ["document-packs"] });
          }}
        />
      )}

      {documents.data?.can_approve && (
        <PackApprovals
          documents={documents.data.documents}
          packs={packs.data?.packs ?? []}
          onDone={() => {
            setError("");
            qc.invalidateQueries({ queryKey: ["documents"] });
            qc.invalidateQueries({ queryKey: ["documents-waiting"] });
          }}
        />
      )}

      <div className="card overflow-x-auto">
        <table className="w-full text-sm">
          <thead className="text-left text-mid">
            <tr>
              <th className="p-3">Document</th>
              <th className="p-3">Type</th>
              <th className="p-3">Description</th>
              <th className="p-3">File</th>
              <th className="p-3">Uploaded</th>
              <th className="p-3">Status</th>
            </tr>
          </thead>
          <tbody>
            {(documents.data?.documents ?? []).map((doc) => (
              <tr key={doc.id} className="border-t border-thin">
                <td className="p-3">
                  <Link to="/documents/$id" params={{ id: String(doc.id) }} className="font-semibold">
                    {doc.display_id}
                  </Link>
                </td>
                <td className="p-3">{doc.type_name}</td>
                <td className="p-3">{doc.description}</td>
                <td className="p-3">{doc.original_filename}</td>
                <td className="p-3">
                  {doc.uploaded_by}
                  {doc.uploaded_at_london ? ` · ${doc.uploaded_at_london}` : ""}
                </td>
                <td className="p-3">
                  {statusLabel(doc.status)}
                  {doc.filing_flag && (
                    <span className="block text-danger">{doc.filing_flag}</span>
                  )}
                </td>
              </tr>
            ))}
            {documents.data?.documents.length === 0 && (
              <tr>
                <td className="p-3 text-mid" colSpan={6}>
                  No documents yet.
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
    </div>
  );
}

function RegisterSigned({
  types,
  packs,
  onDone,
}: {
  types: TypeRow[];
  packs: PackRow[];
  onDone: () => void;
}) {
  const [typeId, setTypeId] = useState("");
  const [description, setDescription] = useState("");
  const [documentDate, setDocumentDate] = useState("");
  const [packId, setPackId] = useState("");
  const [amount, setAmount] = useState("");
  const [settlement, setSettlement] = useState(SETTLEMENTS[0]);
  const [file, setFile] = useState<File | null>(null);
  const [code, setCode] = useState("");
  const [error, setError] = useState("");
  const chosen = types.find((type) => String(type.id) === typeId);
  const register = useMutation({
    mutationFn: () => {
      const body = new FormData();
      if (!file) throw { status: 400, message: "pdf only" } satisfies ApiError;
      body.set("file", file);
      body.set("type_id", typeId);
      body.set("description", description);
      body.set("document_date", documentDate);
      body.set("code", code);
      if (packId) body.set("dividend_pack_id", packId);
      if (chosen?.proposes_journal) {
        body.set("dividend_amount", amount);
        body.set("settlement_method", settlement);
      }
      return api.postForm("/api/documents/import", body);
    },
    onSuccess: () => {
      setError("");
      setCode("");
      setFile(null);
      onDone();
    },
    onError: (err: ApiError) => setError(err.message || "could not register"),
  });
  return (
    <form
      className="card p-6 grid gap-4 md:grid-cols-2"
      onSubmit={(event) => {
        event.preventDefault();
        setError("");
        register.mutate();
      }}
    >
      <div className="md:col-span-2">
        <h2 className="text-xl">Register an already-signed document</h2>
        <p className="text-sm text-mid mt-1">
          Stores the combined SIGNED PDF as signed outside Tally. No stamp is added, and it is not filed again.
        </p>
      </div>
      <label className="text-sm text-mid">
        File
        <input
          className="input mt-1"
          type="file"
          accept="application/pdf,.pdf"
          onChange={(event) => setFile(event.target.files?.[0] ?? null)}
          required
        />
      </label>
      <label className="text-sm text-mid">
        Type
        <select className="input mt-1" value={typeId} onChange={(event) => setTypeId(event.target.value)} required>
          <option value="">Choose a type</option>
          {types.map((type) => (
            <option key={type.id} value={type.id}>
              {type.name}
            </option>
          ))}
        </select>
      </label>
      <label className="text-sm text-mid">
        Description
        <input className="input mt-1" value={description} onChange={(event) => setDescription(event.target.value)} required />
      </label>
      <label className="text-sm text-mid">
        Document date
        <input className="input mt-1" type="date" value={documentDate} onChange={(event) => setDocumentDate(event.target.value)} required />
      </label>
      <label className="text-sm text-mid">
        Dividend pack
        <select className="input mt-1" value={packId} onChange={(event) => setPackId(event.target.value)}>
          <option value="">None</option>
          {packs.map((pack) => (
            <option key={pack.id} value={pack.id}>
              {pack.label}
            </option>
          ))}
        </select>
      </label>
      {chosen?.proposes_journal && (
        <>
          <label className="text-sm text-mid">
            Amount (£)
            <input className="input mt-1" inputMode="decimal" value={amount} onChange={(event) => setAmount(event.target.value)} required />
          </label>
          <label className="text-sm text-mid">
            Settlement
            <select className="input mt-1" value={settlement} onChange={(event) => setSettlement(event.target.value)}>
              {SETTLEMENTS.map((item) => (
                <option key={item} value={item}>
                  {item}
                </option>
              ))}
            </select>
          </label>
        </>
      )}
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
      <div className="flex items-end gap-4">
        <button className="btn-primary" type="submit" disabled={register.isPending}>
          Register
        </button>
        {error && <p className="text-sm text-danger">{error}</p>}
      </div>
    </form>
  );
}

function statusLabel(status: string): string {
  if (status === "signed_outside") return "Signed outside Tally";
  return status.replaceAll("_", " ");
}

function PackApprovals({
  documents,
  packs,
  onDone,
}: {
  documents: Summary[];
  packs: PackRow[];
  onDone: () => void;
}) {
  const groups = new Map<number, Summary[]>();
  for (const doc of documents) {
    if (doc.status !== "pending" || doc.dividend_pack_id == null || doc.version_id == null || !doc.sha256) {
      continue;
    }
    const rows = groups.get(doc.dividend_pack_id) ?? [];
    rows.push(doc);
    groups.set(doc.dividend_pack_id, rows);
  }
  if (groups.size === 0) return null;
  return (
    <div className="space-y-4">
      {[...groups.entries()].map(([packId, docs]) => (
        <PackApproval key={packId} packId={packId} docs={docs} packs={packs} onDone={onDone} />
      ))}
    </div>
  );
}

function PackApproval({
  packId,
  docs,
  packs,
  onDone,
}: {
  packId: number;
  docs: Summary[];
  packs: PackRow[];
  onDone: () => void;
}) {
  const [code, setCode] = useState("");
  const [error, setError] = useState("");
  const label = packs.find((pack) => pack.id === packId)?.label ?? `Pack ${packId}`;
  const approve = useMutation({
    mutationFn: () =>
      api.post(`/api/documents/packs/${packId}/approve`, {
        code,
        documents: docs.map((doc) => ({
          id: doc.id,
          version_id: doc.version_id,
          sha256: doc.sha256,
        })),
      }),
    onSuccess: () => {
      setCode("");
      setError("");
      onDone();
    },
    onError: (err: ApiError) => setError(err.message || "could not approve"),
  });
  return (
    <form
      className="card p-6 space-y-3"
      onSubmit={(event) => {
        event.preventDefault();
        approve.mutate();
      }}
    >
      <h2 className="text-xl">Approve pack</h2>
      <p className="text-sm text-mid">{label}. One code approves every pending document.</p>
      <ul className="text-sm space-y-1">
        {docs.map((doc) => (
          <li key={doc.id}>
            {doc.display_id} · {doc.description}
          </li>
        ))}
      </ul>
      <div className="flex gap-3 items-end">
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
        <button className="btn-primary text-sm" type="submit" disabled={approve.isPending}>
          Approve pack
        </button>
      </div>
      {error && <p className="text-sm text-danger">{error}</p>}
    </form>
  );
}
