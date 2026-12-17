import { createFileRoute, Link } from "@tanstack/react-router";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { api, type ApiError } from "@/lib/api";

export const Route = createFileRoute("/documents_/types")({
  component: TypesPage,
});

interface TypeRow {
  id: number;
  name: string;
  code: string;
  folder_rule: string;
  proposes_journal: boolean;
}

function TypesPage() {
  const qc = useQueryClient();
  const types = useQuery({
    queryKey: ["document-types"],
    queryFn: () =>
      api.get<{ types: TypeRow[]; folder_rules: string[] }>("/api/documents/types"),
  });
  const [name, setName] = useState("");
  const [folderRule, setFolderRule] = useState("");
  const [proposes, setProposes] = useState(false);
  const [error, setError] = useState("");

  const add = useMutation({
    mutationFn: () =>
      api.post("/api/documents/types", {
        name,
        folder_rule: folderRule,
        proposes_journal: proposes,
      }),
    onSuccess: () => {
      setName("");
      setProposes(false);
      setError("");
      qc.invalidateQueries({ queryKey: ["document-types"] });
    },
    onError: (err: ApiError) => setError(err.message),
  });

  return (
    <div className="p-8 md:p-12 space-y-8">
      <header>
        <Link to="/documents" className="text-sm text-mid">
          Documents
        </Link>
        <h1 className="text-4xl mt-2">Types</h1>
      </header>

      <form
        className="card p-6 grid gap-4 md:grid-cols-2"
        onSubmit={(event) => {
          event.preventDefault();
          add.mutate();
        }}
      >
        <label className="text-sm text-mid">
          Name
          <input className="input mt-1" value={name} onChange={(event) => setName(event.target.value)} required />
        </label>
        <label className="text-sm text-mid">
          Folder rule
          <select
            className="input mt-1"
            value={folderRule}
            onChange={(event) => setFolderRule(event.target.value)}
            required
          >
            <option value="">Choose a template</option>
            {(types.data?.folder_rules ?? []).map((rule) => (
              <option key={rule} value={rule}>
                {rule}
              </option>
            ))}
          </select>
        </label>
        <label className="text-sm text-mid flex items-center gap-2">
          <input type="checkbox" checked={proposes} onChange={(event) => setProposes(event.target.checked)} />
          Proposes the dividend voucher journal
        </label>
        <div className="flex items-center gap-4">
          <button className="btn-primary" type="submit" disabled={add.isPending}>
            Add type
          </button>
          {error && <p className="text-sm text-danger">{error}</p>}
        </div>
      </form>

      <ul className="card divide-y divide-[rgb(var(--border))]">
        {(types.data?.types ?? []).map((type) => (
          <li key={type.id} className="p-4">
            <p className="font-semibold">{type.name}</p>
            <p className="text-sm text-mid">
              {type.folder_rule}
              {type.proposes_journal ? " · proposes a journal" : ""}
            </p>
          </li>
        ))}
      </ul>
    </div>
  );
}
