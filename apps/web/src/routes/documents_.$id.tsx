import { createFileRoute, Link } from "@tanstack/react-router";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { api, type ApiError } from "@/lib/api";

export const Route = createFileRoute("/documents_/$id")({
  component: DocumentDetailPage,
});

interface Version {
  id: number;
  version_no: number;
  type_name: string;
  description: string;
  document_date: string;
  original_filename: string;
  sha256: string;
  page_count: number | null;
  uploaded_by: string | null;
  uploaded_at_london: string | null;
  pack_label: string | null;
  settlement_method: string | null;
  has_amount: boolean;
  amount_unmatched: boolean;
}

interface DocLink {
  id: number;
  to_document_id: number | null;
  to_document_display_id: string | null;
  to_journal_id: number | null;
  to_journal_display_id: string | null;
  created_at_london: string | null;
}

interface Detail {
  id: number;
  display_id: string;
  status: string;
  created_at_london: string | null;
  current_version_id: number | null;
  versions: Version[];
  links: DocLink[];
  rejection: { reason: string; by: string; at_london: string | null } | null;
  approval: {
    version_id: number;
    original_sha256: string;
    stamped_body_sha256: string;
    signed_sha256: string;
    void_copy_sha256: string | null;
    approver_name: string;
    approver_user_id: number;
    auth_method: string;
    approved_at_utc: string;
    approved_at_london: string | null;
  } | null;
  filing_status: string | null;
  filing_flag: string | null;
  replaces_document_id: number | null;
  replaces_display_id: string | null;
  replaced_by: { id: number; display_id: string }[];
  carried_journal: {
    id: number;
    display_id: string;
    status: string;
    journal_date: string;
  } | null;
  actions: {
    withdraw: boolean;
    reject: boolean;
    revise: boolean;
    link: boolean;
    approve: boolean;
    retry_filing: boolean;
    recheck: boolean;
    request_void: boolean;
    approve_void: boolean;
    reject_void: boolean;
  };
}

interface Summary {
  id: number;
  display_id: string;
  description: string | null;
}

function DocumentDetailPage() {
  const { id } = Route.useParams();
  const qc = useQueryClient();
  const detail = useQuery({
    queryKey: ["document", id],
    queryFn: () => api.get<Detail>(`/api/documents/${id}`),
  });
  const others = useQuery({
    queryKey: ["documents"],
    queryFn: () => api.get<{ documents: Summary[] }>("/api/documents"),
  });
  const [reason, setReason] = useState("");
  const [linkTo, setLinkTo] = useState("");
  const [journalId, setJournalId] = useState("");
  const [file, setFile] = useState<File | null>(null);
  const [code, setCode] = useState("");
  const [voidReason, setVoidReason] = useState("");
  const [voidCode, setVoidCode] = useState("");
  const [error, setError] = useState("");

  function refresh() {
    qc.invalidateQueries({ queryKey: ["document", id] });
    qc.invalidateQueries({ queryKey: ["documents"] });
    qc.invalidateQueries({ queryKey: ["documents-waiting"] });
  }

  const withdraw = useMutation({
    mutationFn: () => api.post(`/api/documents/${id}/withdraw`),
    onSuccess: refresh,
    onError: (err: ApiError) => setError(err.message),
  });
  const reject = useMutation({
    mutationFn: () => api.post(`/api/documents/${id}/reject`, { reason }),
    onSuccess: () => {
      setReason("");
      refresh();
    },
    onError: (err: ApiError) => setError(err.message),
  });
  const link = useMutation({
    mutationFn: () =>
      api.post(`/api/documents/${id}/links`, {
        to_document_id: linkTo ? Number(linkTo) : null,
        to_journal_id: journalId ? Number(journalId) : null,
      }),
    onSuccess: () => {
      setLinkTo("");
      setJournalId("");
      refresh();
    },
    onError: (err: ApiError) => setError(err.message),
  });
  const approve = useMutation({
    mutationFn: () => {
      const loaded = detail.data;
      const version =
        loaded?.versions.find((item) => item.id === loaded.current_version_id) ??
        loaded?.versions.at(-1);
      if (!version) throw { status: 400, message: "not found" } satisfies ApiError;
      return api.post(`/api/documents/${id}/approve`, {
        code,
        version_id: version.id,
        sha256: version.sha256,
      });
    },
    onSuccess: () => {
      setCode("");
      refresh();
    },
    onError: (err: ApiError) => setError(err.message),
  });
  const retryFiling = useMutation({
    mutationFn: () => api.post(`/api/documents/${id}/filing/retry`),
    onSuccess: refresh,
    onError: (err: ApiError) => setError(err.message),
  });
  const recheckFiling = useMutation({
    mutationFn: () => api.post(`/api/documents/${id}/filing/recheck`),
    onSuccess: refresh,
    onError: (err: ApiError) => setError(err.message),
  });
  const requestVoid = useMutation({
    mutationFn: () => api.post(`/api/documents/${id}/void`, { reason: voidReason }),
    onSuccess: () => {
      setVoidReason("");
      refresh();
    },
    onError: (err: ApiError) => setError(err.message),
  });
  const approveVoid = useMutation({
    mutationFn: () => api.post(`/api/documents/${id}/void-approve`, { code: voidCode }),
    onSuccess: () => {
      setVoidCode("");
      refresh();
    },
    onError: (err: ApiError) => setError(err.message),
  });
  const rejectVoid = useMutation({
    mutationFn: () => api.post(`/api/documents/${id}/void-reject`, { reason: voidReason }),
    onSuccess: () => {
      setVoidReason("");
      refresh();
    },
    onError: (err: ApiError) => setError(err.message),
  });
  const revise = useMutation({
    mutationFn: () => {
      const body = new FormData();
      if (!file) throw { status: 400, message: "pdf only" } satisfies ApiError;
      body.set("file", file);
      return api.postForm(`/api/documents/${id}/versions`, body);
    },
    onSuccess: () => {
      setFile(null);
      refresh();
    },
    onError: (err: ApiError) => setError(err.message),
  });

  const doc = detail.data;
  if (!doc) {
    return <div className="p-8 text-mid">Loading</div>;
  }
  const current = doc.versions.find((version) => version.id === doc.current_version_id) ?? doc.versions.at(-1);

  return (
    <div className="p-8 md:p-12 space-y-8">
      <header>
        <Link to="/documents" className="text-sm text-mid">
          Documents
        </Link>
        <h1 className="text-4xl mt-2">{doc.display_id}</h1>
        <p className="text-mid mt-2">
          {doc.status === "signed_outside" ? "Signed outside Tally" : doc.status.replaceAll("_", " ")}
          {doc.created_at_london ? ` · opened ${doc.created_at_london}` : ""}
        </p>
      </header>

      {doc.rejection && (
        <section className="card p-5">
          <p className="text-[10px] uppercase tracking-widest text-mid mb-2">Sent back</p>
          <p>{doc.rejection.reason}</p>
          <p className="text-sm text-mid mt-1">
            {doc.rejection.by}
            {doc.rejection.at_london ? ` · ${doc.rejection.at_london}` : ""}
          </p>
        </section>
      )}

      {current && (
        <section className="card p-6 space-y-2">
          <p className="text-lg font-semibold">{current.type_name}</p>
          <p>{current.description}</p>
          <p className="text-sm text-mid">
            {current.original_filename} · {current.document_date}
            {current.pack_label ? ` · pack ${current.pack_label}` : ""}
          </p>
          <p className="text-sm text-mid">
            Uploaded by {current.uploaded_by}
            {current.uploaded_at_london ? ` · ${current.uploaded_at_london}` : ""}
          </p>
          {current.settlement_method && (
            <p className="text-sm text-mid">Settlement: {current.settlement_method}</p>
          )}
          {current.amount_unmatched && (
            <p className="text-sm text-danger">
              The amount was not found in the voucher text. This does not block approval.
            </p>
          )}
          {doc.carried_journal && (
            <p className="text-sm">
              Journal{" "}
              <Link to="/journals/$id" params={{ id: String(doc.carried_journal.id) }}>
                {doc.carried_journal.display_id}
              </Link>{" "}
              · {doc.carried_journal.status} · {doc.carried_journal.journal_date}
            </p>
          )}
          {doc.replaces_display_id && doc.replaces_document_id && (
            <p className="text-sm">
              Replaces{" "}
              <Link to="/documents/$id" params={{ id: String(doc.replaces_document_id) }}>
                {doc.replaces_display_id}
              </Link>
            </p>
          )}
          {doc.replaced_by.map((item) => (
            <p key={item.id} className="text-sm">
              Replaced by{" "}
              <Link to="/documents/$id" params={{ id: String(item.id) }}>
                {item.display_id}
              </Link>
            </p>
          ))}
          <p className="text-xs mono break-all">{current.sha256}</p>
          <div className="flex gap-3 pt-2">
            <a
              className="btn-ghost text-sm"
              href={doc.approval ? `/api/documents/${doc.id}/signed?view=1` : `/api/documents/${doc.id}/file?view=1`}
            >
              View
            </a>
            <a
              className="btn-ghost text-sm"
              href={doc.approval ? `/api/documents/${doc.id}/signed` : `/api/documents/${doc.id}/file`}
            >
              Download
            </a>
          </div>
          <iframe
            title={doc.display_id}
            className="w-full h-[480px] mt-3 border border-thin"
            src={doc.approval ? `/api/documents/${doc.id}/signed?view=1` : `/api/documents/${doc.id}/file?view=1`}
          />
        </section>
      )}

      {doc.filing_flag && (
        <section className="card p-5">
          <p className="text-danger font-semibold">{doc.filing_flag}</p>
          <p className="text-sm text-mid mt-1">The approval still stands.</p>
        </section>
      )}

      {doc.approval && (
        <section className="card p-6 space-y-2">
          <h2 className="text-xl">Approval</h2>
          <p>
            {doc.approval.approver_name}, Tally user ID {doc.approval.approver_user_id}
          </p>
          <p className="text-sm">{doc.approval.auth_method}</p>
          <p className="text-sm text-mid">
            {doc.approval.approved_at_london} · UTC {doc.approval.approved_at_utc}
          </p>
          <p className="text-xs mono break-all">Original {doc.approval.original_sha256}</p>
          <p className="text-xs mono break-all">Stamped pages {doc.approval.stamped_body_sha256}</p>
          <p className="text-xs mono break-all">Signed file {doc.approval.signed_sha256}</p>
          {doc.approval.void_copy_sha256 && (
            <p className="text-xs mono break-all">VOID copy {doc.approval.void_copy_sha256}</p>
          )}
        </section>
      )}

      <section className="card p-6 space-y-3">
        <h2 className="text-xl">Versions</h2>
        {doc.versions.map((version) => (
          <div key={version.id} className="border-t border-thin pt-3">
            <p className="font-semibold">
              Version {version.version_no}
              {version.id === doc.current_version_id ? " · current" : ""}
            </p>
            <p className="text-sm">{version.description}</p>
            <p className="text-sm text-mid">
              {version.original_filename} · {version.uploaded_by}
              {version.uploaded_at_london ? ` · ${version.uploaded_at_london}` : ""}
            </p>
            <p className="text-xs mono break-all">{version.sha256}</p>
            <a className="text-sm underline" href={`/api/documents/${doc.id}/file/${version.id}`}>
              Download this version
            </a>
          </div>
        ))}
      </section>

      <section className="card p-6 space-y-3">
        <h2 className="text-xl">Links</h2>
        {doc.links.length === 0 && <p className="text-sm text-mid">No links yet.</p>}
        {doc.links.map((item) => (
          <p key={item.id} className="text-sm">
            {item.to_document_id != null && item.to_document_display_id && (
              <Link to="/documents/$id" params={{ id: String(item.to_document_id) }}>
                {item.to_document_display_id}
              </Link>
            )}
            {item.to_journal_id != null && item.to_journal_display_id && (
              <Link to="/journals/$id" params={{ id: String(item.to_journal_id) }}>
                {item.to_journal_display_id}
              </Link>
            )}
            {item.created_at_london ? ` · ${item.created_at_london}` : ""}
          </p>
        ))}
        {doc.actions.link && (
          <form
            className="grid gap-3 md:grid-cols-3"
            onSubmit={(event) => {
              event.preventDefault();
              setError("");
              link.mutate();
            }}
          >
            <select className="input" value={linkTo} onChange={(event) => setLinkTo(event.target.value)}>
              <option value="">Link a document</option>
              {(others.data?.documents ?? [])
                .filter((item) => item.id !== doc.id)
                .map((item) => (
                  <option key={item.id} value={item.id}>
                    {item.display_id} {item.description ?? ""}
                  </option>
                ))}
            </select>
            <input
              className="input"
              placeholder="Journal id"
              value={journalId}
              onChange={(event) => setJournalId(event.target.value)}
            />
            <button className="btn-ghost" type="submit">
              Add link
            </button>
          </form>
        )}
      </section>

      <section className="flex flex-wrap gap-3 items-end">
        {doc.actions.withdraw && (
          <button className="btn-ghost" onClick={() => withdraw.mutate()}>
            Withdraw
          </button>
        )}
        {doc.actions.reject && (
          <form
            className="flex gap-2"
            onSubmit={(event) => {
              event.preventDefault();
              setError("");
              reject.mutate();
            }}
          >
            <input
              className="input"
              value={reason}
              onChange={(event) => setReason(event.target.value)}
              placeholder="Reason"
              required
            />
            <button className="btn-ghost" type="submit">
              Reject
            </button>
          </form>
        )}
        {doc.actions.approve && current && (
          <form
            className="flex gap-2 items-end"
            onSubmit={(event) => {
              event.preventDefault();
              setError("");
              approve.mutate();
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
        {doc.actions.retry_filing && (
          <button className="btn-primary text-sm" onClick={() => retryFiling.mutate()}>
            Retry filing
          </button>
        )}
        {doc.actions.recheck && (
          <button className="btn-ghost text-sm" onClick={() => recheckFiling.mutate()}>
            Re-check OneDrive
          </button>
        )}
        {doc.status === "voided" && (
          <a className="btn-ghost text-sm" href={`/api/documents/${doc.id}/void-copy`}>
            Download VOID copy
          </a>
        )}
        {doc.actions.request_void && (
          <form
            className="flex gap-2"
            onSubmit={(event) => {
              event.preventDefault();
              setError("");
              requestVoid.mutate();
            }}
          >
            <input
              className="input"
              value={voidReason}
              onChange={(event) => setVoidReason(event.target.value)}
              placeholder="Reason for void"
              required
            />
            <button className="btn-ghost" type="submit">
              Request void
            </button>
          </form>
        )}
        {doc.actions.approve_void && (
          <form
            className="flex gap-2 items-end"
            onSubmit={(event) => {
              event.preventDefault();
              setError("");
              approveVoid.mutate();
            }}
          >
            <label className="text-sm text-mid">
              One-time code
              <input
                className="input mt-1"
                inputMode="numeric"
                autoComplete="one-time-code"
                value={voidCode}
                onChange={(event) => setVoidCode(event.target.value)}
                required
              />
            </label>
            <button className="btn-primary text-sm" type="submit">
              Approve void
            </button>
          </form>
        )}
        {doc.actions.reject_void && (
          <form
            className="flex gap-2"
            onSubmit={(event) => {
              event.preventDefault();
              setError("");
              rejectVoid.mutate();
            }}
          >
            <input
              className="input"
              value={voidReason}
              onChange={(event) => setVoidReason(event.target.value)}
              placeholder="Reason"
              required
            />
            <button className="btn-ghost" type="submit">
              Reject void
            </button>
          </form>
        )}
        {doc.actions.revise && (
          <form
            className="flex gap-2 items-center"
            onSubmit={(event) => {
              event.preventDefault();
              setError("");
              revise.mutate();
            }}
          >
            <input
              className="input"
              type="file"
              accept="application/pdf,.pdf"
              onChange={(event) => setFile(event.target.files?.[0] ?? null)}
            />
            <button className="btn-primary" type="submit">
              Revise
            </button>
          </form>
        )}
        {error && <p className="text-sm text-danger">{error}</p>}
      </section>
    </div>
  );
}
