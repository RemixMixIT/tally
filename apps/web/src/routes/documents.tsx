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
}

const SETTLEMENTS = [
  "Credited to director's loan",
  "Paid in cash from Tide",
];

function DocumentsPage() {
  const qc = useQueryClient();
  const documents = useQuery({
    queryKey: ["documents"],
    queryFn: () => api.get<{ documents: Summary[] }>("/api/documents"),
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
                <td className="p-3">{doc.status.replaceAll("_", " ")}</td>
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
