import { createFileRoute } from "@tanstack/react-router";
import { useMutation } from "@tanstack/react-query";
import { useState } from "react";
import { api, type ApiError } from "@/lib/api";

export const Route = createFileRoute("/verify")({
  component: VerifyPage,
});

interface VerifyResult {
  matched: boolean;
  kind: string | null;
  sha256: string;
  display_id: string | null;
  type_name: string | null;
  approver_name: string | null;
  approved_at_london: string | null;
  approved_at_utc: string | null;
  voided: boolean;
  audit_chain: string;
  message: string | null;
}

function kindLabel(kind: string | null): string {
  if (kind === "signed") return "signed file";
  if (kind === "stamped") return "stamped pages";
  if (kind === "original") return "original upload";
  if (kind === "void") return "VOID copy";
  return "no match";
}

function VerifyPage() {
  const [file, setFile] = useState<File | null>(null);
  const [error, setError] = useState("");
  const check = useMutation({
    mutationFn: () => {
      if (!file) throw { status: 400, message: "file is required" } satisfies ApiError;
      const body = new FormData();
      body.set("file", file);
      return api.postForm<VerifyResult>("/api/documents/verify", body);
    },
    onSuccess: () => setError(""),
    onError: (err: ApiError) => setError(err.message || "could not check"),
  });
  const result = check.data;

  return (
    <div className="p-8 md:p-12 space-y-8 max-w-3xl">
      <header>
        <h1 className="text-4xl">Verify</h1>
        <p className="text-mid mt-2">
          Drop a file. Tally hashes it and does not keep it.
        </p>
      </header>
      <form
        className="card p-6 space-y-4"
        onSubmit={(event) => {
          event.preventDefault();
          setError("");
          check.mutate();
        }}
      >
        <input
          className="input"
          type="file"
          onChange={(event) => setFile(event.target.files?.[0] ?? null)}
          required
        />
        <button className="btn-primary" type="submit" disabled={check.isPending}>
          {check.isPending ? "Checking…" : "Check"}
        </button>
        {error && <p className="text-sm text-danger">{error}</p>}
      </form>
      {result && (
        <section className="card p-6 space-y-2">
          <p className="text-lg font-semibold">
            {result.matched ? "Match" : "No match"}
            {result.matched ? ` · ${kindLabel(result.kind)}` : ""}
          </p>
          {result.display_id && (
            <p>
              {result.display_id}
              {result.type_name ? ` · ${result.type_name}` : ""}
            </p>
          )}
          {result.approver_name && (
            <p className="text-sm text-mid">
              {result.approver_name}
              {result.approved_at_london ? ` · ${result.approved_at_london}` : ""}
              {result.approved_at_utc ? ` · UTC ${result.approved_at_utc}` : ""}
            </p>
          )}
          {result.voided && <p>This document is void.</p>}
          {result.message && <p>{result.message}</p>}
          <p className="text-xs mono break-all">{result.sha256}</p>
        </section>
      )}
    </div>
  );
}
