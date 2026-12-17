import { createFileRoute, Link } from "@tanstack/react-router";
import { useQuery } from "@tanstack/react-query";
import { api } from "@/lib/api";
import { formatMoney } from "@/lib/format";

export const Route = createFileRoute("/director-loan")({
  component: DirectorLoanPage,
});

interface StatementLine {
  date: string;
  description: string;
  source: string;
  linked_document: string;
  debit_pence: number | null;
  credit_pence: number | null;
  running_balance_pence: number | null;
  owes: string;
}

interface Statement {
  balance_pence: number;
  owes: string;
  lines: StatementLine[];
  exceptions: StatementLine[];
}

interface Report {
  spending_pence: number;
  profit_pence: number;
  reserves_pence: number;
  dividends_pence: number;
  categories: { category_id: number; name: string; amount_pence: number; excluded_from_profit: boolean }[];
}

const COLUMNS = [
  "Date",
  "Description or narration",
  "Source",
  "Linked document",
  "Paid to John or charged to him (Dr)",
  "Owed to John or paid in by him (Cr)",
  "Running balance",
  "Who owes whom",
] as const;

function DirectorLoanPage() {
  const statement = useQuery({
    queryKey: ["director-loan"],
    queryFn: () => api.get<Statement>("/api/journals/director-loan"),
  });
  const report = useQuery({
    queryKey: ["journal-reports"],
    queryFn: () => api.get<Report>("/api/journals/reports"),
  });
  const data = statement.data;

  return (
    <div className="p-8 md:p-12 space-y-8">
      <header className="flex items-end justify-between gap-4">
        <div>
          <p className="text-xs uppercase tracking-widest text-mid mb-2">Director Loan</p>
          <h1 className="text-4xl">Statement</h1>
        </div>
        <div className="flex gap-3">
          <Link to="/journals" className="btn-ghost text-sm">
            Journals
          </Link>
          <a className="btn-ghost text-sm" href="/api/journals/director-loan?format=csv">
            Export CSV
          </a>
        </div>
      </header>

      {statement.isError && <p className="text-sm text-danger">Could not load the statement.</p>}

      {data && (
        <section className="card p-6">
          <p className="text-[10px] uppercase tracking-widest text-mid mb-2">Balance</p>
          <p className={`font-extrabold text-3xl mono ${data.owes === "Overdrawn" ? "text-danger" : ""}`}>
            {formatMoney(data.balance_pence)}
          </p>
          <p className="text-sm mt-2">{data.owes}</p>
          <p className="text-sm text-mid mt-2">
            Business accounts and approved journals. Personal-account rows are exceptions and are not counted.
          </p>
        </section>
      )}

      {report.data && (
        <section className="card p-6 space-y-2">
          <p className="text-[10px] uppercase tracking-widest text-mid">Dividends, profit and reserves</p>
          <p className="text-sm">
            Dividends {formatMoney(report.data.dividends_pence)}. Profit {formatMoney(report.data.profit_pence)}. Reserves {formatMoney(report.data.reserves_pence)}.
          </p>
          <p className="text-sm text-mid">
            Dividends stay in the category total and on this statement. They are excluded from spending, profit and reserves.
          </p>
        </section>
      )}

      {data && <Lines title="Statement" lines={data.lines} />}
      {data && data.exceptions.length > 0 && (
        <Lines title="Exceptions" lines={data.exceptions} />
      )}
    </div>
  );
}

function Lines({ title, lines }: { title: string; lines: StatementLine[] }) {
  return (
    <section className="card overflow-x-auto">
      <h2 className="p-4 text-lg font-semibold">{title}</h2>
      <table className="w-full text-sm">
        <thead className="text-left text-mid">
          <tr>
            {COLUMNS.map((column) => (
              <th key={column} className="p-3 font-medium">
                {column}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {lines.map((line, index) => (
            <tr key={`${line.source}-${line.date}-${index}`} className="border-t border-thin align-top">
              <td className="p-3 whitespace-nowrap">{line.date}</td>
              <td className="p-3">{line.description}</td>
              <td className="p-3 whitespace-nowrap">{line.source}</td>
              <td className="p-3">{line.linked_document}</td>
              <td className="p-3">{line.debit_pence == null ? "" : formatMoney(line.debit_pence)}</td>
              <td className="p-3">{line.credit_pence == null ? "" : formatMoney(line.credit_pence)}</td>
              <td className="p-3">
                {line.running_balance_pence == null ? "" : formatMoney(line.running_balance_pence)}
              </td>
              <td className={`p-3 ${line.owes === "Overdrawn" ? "text-danger" : ""}`}>{line.owes}</td>
            </tr>
          ))}
          {lines.length === 0 && (
            <tr>
              <td className="p-3 text-mid" colSpan={COLUMNS.length}>
                No rows.
              </td>
            </tr>
          )}
        </tbody>
      </table>
    </section>
  );
}
