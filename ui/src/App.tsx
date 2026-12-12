/**
 * M11-03: the Studio shell — a 240px collapsible sidebar (Get started /
 * Products / Manage / Recent sessions / Quick Access) around a tiny
 * hash router. The design language follows the Browser Use Cloud
 * reference: white canvas, #fafafa rail, #f3f4f6 pills, hairline borders.
 */
import { useCallback, useEffect, useState } from "react";
import {
  BarChart3,
  BookOpen,
  ChevronRight,
  Globe,
  History,
  Home,
  Key,
  Lock,
  PanelLeftClose,
  PanelLeftOpen,
  Terminal,
  Users,
  Wrench,
} from "lucide-react";
import { api, type SessionRow } from "./api";
import RuntimeProvisionOverlay from "./studio/RuntimeProvisionOverlay";
import AgentsView from "./studio/AgentsView";
import BrowsersView from "./views/BrowsersView";
import HistoryView from "./views/HistoryView";
import UsageView from "./views/UsageView";
import ConfigurationView from "./views/ConfigurationView";
import { AgentSetupModal, ApiKeyModal, DocsModal } from "./quick/QuickAccess";

type Route =
  | { view: "home" }
  | { view: "agents"; sessionId: string }
  | { view: "browsers" }
  | { view: "history" }
  | { view: "usage" }
  | { view: "configuration" };

function parseHash(): Route {
  const hash = location.hash.replace(/^#\/?/, "");
  const [head, tail] = hash.split("/");
  switch (head) {
    case "browsers":
      return { view: "browsers" };
    case "history":
      return { view: "history" };
    case "usage":
      return { view: "usage" };
    case "configuration":
      return { view: "configuration" };
    case "agents":
      return { view: "agents", sessionId: tail ?? "" };
    default:
      return { view: "home" };
  }
}

function nav(route: Route) {
  const hash =
    route.view === "agents"
      ? `#/agents/${route.sessionId}`
      : route.view === "home"
        ? "#/"
        : `#/${route.view}`;
  if (location.hash === hash) return;
  location.hash = hash;
}

export default function App() {
  const [route, setRoute] = useState<Route>(parseHash);
  const [collapsed, setCollapsed] = useState(false);
  const [sessions, setSessions] = useState<SessionRow[]>([]);
  const [activeSession, setActiveSession] = useState<string | null>(null);
  const [apiKeyOpen, setApiKeyOpen] = useState(false);
  const [setupOpen, setSetupOpen] = useState(false);
  const [docsOpen, setDocsOpen] = useState(false);
  const [toast, setToast] = useState<string | null>(null);

  useEffect(() => {
    const onHash = () => setRoute(parseHash());
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, []);

  const refreshSessions = useCallback(async () => {
    try {
      const doc = await api.sessions();
      const items = (doc.items ?? []) as SessionRow[];
      items.sort((a, b) => (b.createdAt ?? "").localeCompare(a.createdAt ?? ""));
      setSessions(items.slice(0, 6));
    } catch {
      setSessions([]);
    }
  }, []);

  useEffect(() => {
    // M13-01 (D8): seed the shared local key BEFORE the first /api/v4
    // poll — under an enabled gate every v4 call needs the key even on
    // loopback, and the key previously only landed in localStorage after
    // manually opening the API-key modal. /api/v1 is loopback-trusted,
    // so this bootstrap works with zero modal round-trips.
    void api.seedApiKey().then(refreshSessions);
    const timer = setInterval(() => void refreshSessions(), 5000);
    return () => clearInterval(timer);
  }, [refreshSessions]);

  useEffect(() => {
    if (route.view === "agents") setActiveSession(route.sessionId || null);
  }, [route]);

  useEffect(() => {
    if (!toast) return;
    const t = setTimeout(() => setToast(null), 2200);
    return () => clearTimeout(t);
  }, [toast]);

  const openSession = useCallback(
    (id: string) => {
      setActiveSession(id);
      nav({ view: "agents", sessionId: id });
    },
    [],
  );

  return (
    <div className="flex h-full">
      <RuntimeProvisionOverlay />
      {/* ---- Left sidebar (240px, collapsible) ---- */}
      <aside
        className={`flex shrink-0 flex-col border-r border-hairline bg-surface transition-all ${
          collapsed ? "w-[56px]" : "w-sidebar"
        }`}
      >
        <div className="flex items-center justify-between px-3 py-3">
          <div className="flex items-center gap-2">
            <div className="grid h-7 w-7 place-items-center rounded-full border border-ink text-[11px] font-bold">
              BU
            </div>
            {!collapsed && (
              <span className="text-[13px] font-semibold tracking-tight">
                Browser Use
              </span>
            )}
          </div>
          <button
            aria-label="Toggle sidebar"
            className="rounded-md p-1.5 text-muted hover:bg-pill hover:text-ink"
            onClick={() => setCollapsed((c) => !c)}
          >
            {collapsed ? <PanelLeftOpen size={16} /> : <PanelLeftClose size={16} />}
          </button>
        </div>

        <nav className="thin-scroll flex-1 overflow-y-auto px-2 pb-2 text-[13px]">
          <SidebarSection label="Get started" collapsed={collapsed}>
            <SidebarItem icon={<Home size={15} />} label="Home" active={route.view === "home"} onClick={() => nav({ view: "home" })} collapsed={collapsed} />
          </SidebarSection>
          <SidebarSection label="Products" collapsed={collapsed}>
            <SidebarItem icon={<Users size={15} />} label="Agents" active={route.view === "agents"} onClick={() => (activeSession ? openSession(activeSession) : nav({ view: "home" }))} collapsed={collapsed} />
            <SidebarItem icon={<Globe size={15} />} label="Browsers" active={route.view === "browsers"} onClick={() => nav({ view: "browsers" })} collapsed={collapsed} />
          </SidebarSection>
          <SidebarSection label="Manage" collapsed={collapsed}>
            <SidebarItem icon={<History size={15} />} label="History" active={route.view === "history"} onClick={() => nav({ view: "history" })} collapsed={collapsed} />
            <SidebarItem icon={<BarChart3 size={15} />} label="Usage" active={route.view === "usage"} onClick={() => nav({ view: "usage" })} collapsed={collapsed} />
            <SidebarItem icon={<Wrench size={15} />} label="Configuration" trailing={<ChevronRight size={14} />} active={route.view === "configuration"} onClick={() => nav({ view: "configuration" })} collapsed={collapsed} />
          </SidebarSection>

          {!collapsed && (
            <div className="mt-3 px-2">
              <div className="text-[11px] font-medium text-muted">Recent sessions</div>
              <div className="mt-1.5 space-y-0.5">
                {sessions.length === 0 && (
                  <div className="rounded-md px-2 py-1.5 text-[12px] text-muted">
                    No sessions yet
                  </div>
                )}
                {sessions.map((s) => {
                  const title = s.title || s.task || s.id.slice(0, 14);
                  const active = s.id === activeSession && route.view === "agents";
                  const live = s.status === "running" || s.status === "dispatching";
                  return (
                    <button
                      key={s.id}
                      onClick={() => openSession(s.id)}
                      className={`group flex w-full items-center gap-1.5 rounded-lg px-2 py-1.5 text-left text-[12.5px] ${
                        active ? "bg-pill text-ink" : "text-ink/80 hover:bg-pill/70"
                      }`}
                    >
                      <span className="truncate">{title}</span>
                      {live && (
                        <span className="pulse-dot ml-auto h-1.5 w-1.5 rounded-full bg-emerald-500" />
                      )}
                    </button>
                  );
                })}
              </div>
            </div>
          )}
        </nav>

        <div className="border-t border-hairline px-2 py-2 text-[13px]">
          <SidebarSection label="Quick Access" collapsed={collapsed}>
            <SidebarItem icon={<Key size={15} />} label="API Key" trailing={<Key size={12} className="opacity-0" />} onClick={() => setApiKeyOpen(true)} collapsed={collapsed} />
            <SidebarItem icon={<Terminal size={15} />} label="Agent Setup" onClick={() => setSetupOpen(true)} collapsed={collapsed} />
            <SidebarItem icon={<BookOpen size={15} />} label="Documentation" onClick={() => setDocsOpen(true)} collapsed={collapsed} />
          </SidebarSection>
          {!collapsed && (
            <div className="mt-2 flex items-center gap-1.5 px-2 pb-1 text-[11px] text-muted">
              <Lock size={11} />
              Local First · Zero Telemetry
            </div>
          )}
        </div>
      </aside>

      {/* ---- Main pane ---- */}
      <main className="min-w-0 flex-1 bg-canvas">
        {route.view === "home" && (
          <AgentsView
            homeMode
            sessionId={null}
            onSessionCreated={openSession}
            toast={setToast}
          />
        )}
        {route.view === "agents" && (
          <AgentsView
            sessionId={route.sessionId || null}
            onSessionCreated={openSession}
            toast={setToast}
          />
        )}
        {route.view === "browsers" && <BrowsersView toast={setToast} />}
        {route.view === "history" && <HistoryView onOpenSession={openSession} />}
        {route.view === "usage" && <UsageView />}
        {route.view === "configuration" && <ConfigurationView toast={setToast} />}
      </main>

      {apiKeyOpen && (
        <ApiKeyModal
          onClose={() => setApiKeyOpen(false)}
          toast={setToast}
        />
      )}
      {setupOpen && <AgentSetupModal onClose={() => setSetupOpen(false)} />}
      {docsOpen && <DocsModal onClose={() => setDocsOpen(false)} />}

      {toast && (
        <div
          role="status"
          className="fixed bottom-5 left-1/2 z-50 -translate-x-1/2 rounded-full bg-ink px-4 py-2 text-[12.5px] text-white shadow-lg"
        >
          {toast}
        </div>
      )}
    </div>
  );
}

function SidebarSection({
  label,
  children,
  collapsed,
}: {
  label: string;
  children: React.ReactNode;
  collapsed: boolean;
}) {
  if (collapsed) return <div className="mb-1 space-y-0.5">{children}</div>;
  return (
    <div className="mb-2">
      <div className="px-2 pb-1 pt-2 text-[11px] font-medium text-muted">{label}</div>
      <div className="space-y-0.5">{children}</div>
    </div>
  );
}

function SidebarItem({
  icon,
  label,
  trailing,
  active,
  onClick,
  collapsed,
}: {
  icon: React.ReactNode;
  label: string;
  trailing?: React.ReactNode;
  active?: boolean;
  onClick: () => void;
  collapsed: boolean;
}) {
  return (
    <button
      onClick={onClick}
      title={collapsed ? label : undefined}
      className={`flex w-full items-center gap-2.5 rounded-lg px-2 py-1.5 text-left ${
        active ? "bg-pill font-medium text-ink" : "text-ink/85 hover:bg-pill/70"
      }`}
    >
      <span className="shrink-0 text-muted">{icon}</span>
      {!collapsed && <span className="truncate">{label}</span>}
      {!collapsed && trailing && <span className="ml-auto">{trailing}</span>}
    </button>
  );
}
