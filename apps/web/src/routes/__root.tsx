import {
  createRootRouteWithContext,
  Outlet,
  Link,
  useNavigate,
  useRouterState,
} from "@tanstack/react-router";
import type { QueryClient } from "@tanstack/react-query";
import { useQuery } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import { api } from "@/lib/api";
import type { MeResponse } from "@/types/api";
import {
  LayoutDashboard,
  ReceiptText,
  FolderTree,
  ListFilter,
  ArrowLeftRight,
  Wallet,
  CalendarClock,
  Landmark,
  Upload,
  Settings,
  LogOut,
  LineChart,
  AlarmClock,
  Scale,
  Tags,
  Flag,
  FileText,
  ShieldCheck,
  BookOpen,
  Banknote,
  Receipt,
  PieChart,
  Sparkles,
  BarChart3,
  Target,
  TrendingUp,
  PiggyBank,
  Menu,
  X,
} from "lucide-react";

export const Route = createRootRouteWithContext<{
  queryClient: QueryClient;
}>()({
  component: RootLayout,
});

function AppNav({
  waiting,
}: {
  waiting?: {
    documents_waiting: number;
    filing_failed: number;
    journals_waiting: number;
    can_open: boolean;
  };
}) {
  return (
    <>
      <NavItem to="/" icon={<LayoutDashboard className="size-[18px]" />}>
        Dashboard
      </NavItem>
      <NavItem to="/ahead" icon={<TrendingUp className="size-[18px]" />}>
        Ahead
      </NavItem>
      <NavItem to="/expenditure" icon={<BarChart3 className="size-[18px]" />}>
        Expenditure
      </NavItem>
      <NavItem to="/transactions" icon={<ReceiptText className="size-[18px]" />}>
        Transactions
      </NavItem>
      <NavItem to="/receipts" icon={<Receipt className="size-[18px]" />}>
        Receipts
      </NavItem>
      {waiting?.can_open && (
        <NavItem to="/documents" icon={<FileText className="size-[18px]" />}>
          Documents
          {waiting.documents_waiting > 0 ? ` (${waiting.documents_waiting})` : ""}
          {waiting.filing_failed > 0 ? " · Filing check failed" : ""}
        </NavItem>
      )}
      {waiting?.can_open && (
        <NavItem to="/verify" icon={<ShieldCheck className="size-[18px]" />}>
          Verify
        </NavItem>
      )}
      {waiting?.can_open && (
        <NavItem to="/journals" icon={<BookOpen className="size-[18px]" />}>
          Journals
          {waiting.journals_waiting > 0 ? ` (${waiting.journals_waiting})` : ""}
        </NavItem>
      )}
      {waiting?.can_open && (
        <NavItem to="/director-loan" icon={<Banknote className="size-[18px]" />}>
          Director Loan
        </NavItem>
      )}
      <NavItem to="/claims" icon={<Flag className="size-[18px]" />}>
        Claims
      </NavItem>
      <NavItem to="/director" icon={<Tags className="size-[18px]" />}>
        Director payments
      </NavItem>
      <NavItem to="/review" icon={<ListFilter className="size-[18px]" />}>
        Review
      </NavItem>
      <NavItem to="/transfers" icon={<ArrowLeftRight className="size-[18px]" />}>
        Transfers
      </NavItem>
      <NavItem to="/categories" icon={<FolderTree className="size-[18px]" />}>
        Categories
      </NavItem>
      <NavItem to="/budgets" icon={<Wallet className="size-[18px]" />}>
        Budgets
      </NavItem>
      <NavItem to="/bills" icon={<CalendarClock className="size-[18px]" />}>
        Regular payments
      </NavItem>
      <NavItem to="/reminders" icon={<AlarmClock className="size-[18px]" />}>
        Reminders
      </NavItem>
      <NavItem to="/banks" icon={<Landmark className="size-[18px]" />}>
        Banks
      </NavItem>
      <NavItem to="/investments" icon={<LineChart className="size-[18px]" />}>
        Investments
      </NavItem>
      <NavItem to="/valuations" icon={<Scale className="size-[18px]" />}>
        Assets
      </NavItem>
      <NavItem to="/net-worth" icon={<PieChart className="size-[18px]" />}>
        Net worth
      </NavItem>
      <NavItem to="/retirement" icon={<Target className="size-[18px]" />}>
        Retirement
      </NavItem>
      <NavItem to="/retirement-forecast" icon={<PiggyBank className="size-[18px]" />}>
        Retirement forecast
      </NavItem>
      <NavItem to="/forecasts" icon={<Sparkles className="size-[18px]" />}>
        Forecasts
      </NavItem>
      <NavItem to="/import" icon={<Upload className="size-[18px]" />}>
        Import CSV
      </NavItem>
      <NavItem to="/settings" icon={<Settings className="size-[18px]" />}>
        Settings
      </NavItem>
    </>
  );
}

function RootLayout() {
  const navigate = useNavigate();
  const [menuOpen, setMenuOpen] = useState(false);
  const pathname = useRouterState({
    select: (s) => s.location.pathname,
  });
  const { data: me, isPending } = useQuery({
    queryKey: ["me"],
    queryFn: () => api.get<MeResponse>("/auth/me"),
  });
  const waiting = useQuery({
    queryKey: ["documents-waiting"],
    queryFn: () =>
      api.get<{
        documents_waiting: number;
        filing_failed: number;
        journals_waiting: number;
        can_open: boolean;
      }>("/api/documents/waiting-count"),
    enabled: me?.authenticated === true,
  });

  useEffect(() => {
    // Dev-only: skip the auth redirects so any page can be previewed via `npm run dev`
    // without logging in. `import.meta.env.DEV` is false in production builds, so the
    // deployed app is unaffected.
    if (import.meta.env.DEV) return;
    if (isPending) return;
    const path = window.location.pathname;
    if (me?.setup_required && path !== "/setup") {
      navigate({ to: "/setup" });
    } else if (
      !me?.setup_required &&
      !me?.authenticated &&
      path !== "/login" &&
      path !== "/setup"
    ) {
      navigate({ to: "/login" });
    } else if (me?.authenticated && (path === "/login" || path === "/setup")) {
      navigate({ to: "/" });
    }
  }, [me, isPending, navigate]);

  // Close the mobile drawer whenever the route changes.
  useEffect(() => {
    setMenuOpen(false);
  }, [pathname]);

  if (isPending) {
    return (
      <div className="min-h-screen grid place-items-center text-mid text-sm">
        Loading
      </div>
    );
  }

  if (!me?.authenticated && !import.meta.env.DEV) {
    return (
      <div className="min-h-screen grid place-items-center px-6">
        <Outlet />
      </div>
    );
  }

  const signOut = async () => {
    await api.post("/auth/logout");
    window.location.href = "/login";
  };

  return (
    <div className="min-h-screen flex flex-col md:flex-row">
      {/* Mobile top bar */}
      <header className="md:hidden sticky top-0 z-40 flex items-center justify-between border-b border-thin bg-soft px-4 py-3">
        <Link to="/" className="text-xl font-extrabold tracking-tight">
          Tally
        </Link>
        <button
          onClick={() => setMenuOpen(true)}
          aria-label="Open menu"
          aria-expanded={menuOpen}
          className="p-2 -mr-2 text-mid hover:text-ink"
        >
          <Menu className="size-6" />
        </button>
      </header>

      {/* Mobile drawer */}
      {menuOpen && (
        <div className="md:hidden fixed inset-0 z-50">
          <div
            className="absolute inset-0 bg-black/40"
            onClick={() => setMenuOpen(false)}
          />
          <div className="absolute inset-y-0 left-0 w-72 max-w-[85vw] bg-soft border-r border-thin flex flex-col">
            <div className="flex items-center justify-between px-6 pt-6 pb-4">
              <Link to="/" className="text-2xl font-extrabold tracking-tight">
                Tally
              </Link>
              <button
                onClick={() => setMenuOpen(false)}
                aria-label="Close menu"
                className="p-2 -mr-2 text-mid hover:text-ink"
              >
                <X className="size-6" />
              </button>
            </div>
            <nav className="flex-1 overflow-y-auto px-3 space-y-0.5">
              <AppNav waiting={waiting.data} />
            </nav>
            <div className="px-4 py-4 border-t border-thin text-xs text-mid space-y-1.5">
              <p className="font-medium text-ink">{me?.username}</p>
              <button
                onClick={signOut}
                className="inline-flex items-center gap-1.5 hover:text-ink"
              >
                <LogOut className="size-3.5" /> Sign out
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Desktop sidebar */}
      <aside className="w-60 shrink-0 border-r border-thin bg-soft hidden md:flex flex-col">
        <Link
          to="/"
          className="px-6 pt-6 pb-7 text-2xl font-extrabold tracking-tight"
        >
          Tally
        </Link>
        <nav className="flex-1 px-3 space-y-0.5">
          <AppNav waiting={waiting.data} />
        </nav>
        <div className="px-4 py-4 border-t border-thin text-xs text-mid space-y-1.5">
          <p className="font-medium text-ink">{me?.username}</p>
          <button
            onClick={signOut}
            className="inline-flex items-center gap-1.5 hover:text-ink"
          >
            <LogOut className="size-3.5" /> Sign out
          </button>
        </div>
      </aside>
      {/* overflow-x-clip (not hidden): hidden forces overflow-y to auto, which clips
          popovers that hang off filter bars (e.g. the transactions account dropdown). */}
      <main className="flex-1 min-w-0 overflow-x-clip">
        <Outlet />
      </main>
    </div>
  );
}

function NavItem({
  to,
  icon,
  children,
}: {
  to: string;
  icon: React.ReactNode;
  children: React.ReactNode;
}) {
  return (
    <Link
      to={to}
      className="flex items-center gap-2.5 px-3 py-2 text-sm text-mid hover:bg-cream hover:text-ink transition-colors [&.active]:bg-cream [&.active]:text-ink [&.active]:font-semibold"
      activeProps={{ className: "active" }}
    >
      {icon}
      {children}
    </Link>
  );
}
