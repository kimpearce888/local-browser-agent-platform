import { ApiClient, renderStatus } from "./api";
import { ControlPlaneApi } from "./controlPlane";
import {
  buildViewer,
  renderAgents,
  renderApprovals,
  renderAudit,
  renderBrowsers,
  renderDiagnostics,
  renderExtensions,
  renderIntegrations,
  renderModels,
  renderOverview,
  renderProfiles,
  renderRecordings,
  renderProxies,
  renderRuns,
  renderSessions,
  renderTeams,
  renderView,
  renderWizard,
  renderWorkflows,
  renderWorkspaces,
  type ViewerHandles,
} from "./views";
import { viewFromHash, type ViewId } from "./lib/control";

async function bootstrap(): Promise<void> {
  const target = document.getElementById("meta");
  const health = document.getElementById("health");
  if (!target || !health) return;
  const client = new ApiClient();
  try {
    const [meta, h] = await Promise.all([client.meta(), client.healthz()]);
    target.textContent = renderStatus(meta, h);
    health.classList.add(h.status === "ok" ? "ok" : "bad");
  } catch (err) {
    target.textContent = `API server unreachable on this origin: ${String(err)}`;
    health.classList.add("bad");
  }
}

function labelFor(view: ViewId): string {
  const labels: Record<ViewId, string> = {
    overview: "Overview",
    wizard: "Setup Wizard",
    agents: "Agents",
    runs: "Runs & Live Viewer",
    sessions: "Sessions",
    browsers: "Browsers",
    profiles: "Profiles",
    models: "Models & Qualification",
    diagnostics: "Diagnostics",
    proxies: "Proxies",
    extensions: "Extensions & Stealth",
    integrations: "Integrations & Webhooks",
    approvals: "Approvals & Secrets",
    audit: "Audit & IAM",
    teams: "Teams",
    workspaces: "Workspaces",
    workflows: "Workflows & Schedules",
    recordings: "Recordings & HAR",
  };
  return labels[view];
}

function wireControlPlane(): void {
  const nav = document.getElementById("nav");
  const app = document.getElementById("views");
  if (!nav || !app) return;

  const api = new ControlPlaneApi();
  const viewer: ViewerHandles = buildViewer();

  const views: Record<ViewId, HTMLElement> = {
    overview: document.createElement("section"),
    wizard: document.createElement("section"),
    agents: document.createElement("section"),
    runs: document.createElement("section"),
    sessions: document.createElement("section"),
    browsers: document.createElement("section"),
    profiles: document.createElement("section"),
    models: document.createElement("section"),
    diagnostics: document.createElement("section"),
    proxies: document.createElement("section"),
    extensions: document.createElement("section"),
    integrations: document.createElement("section"),
    approvals: document.createElement("section"),
    audit: document.createElement("section"),
    teams: document.createElement("section"),
    workspaces: document.createElement("section"),
    workflows: document.createElement("section"),
    recordings: document.createElement("section"),
  };
  const loaders: Record<ViewId, () => Promise<void>> = {
    overview: () => renderOverview(views.overview, api, viewer.target),
    wizard: () => renderWizard(views.wizard, api),
    agents: () => renderAgents(views.agents, api),
    runs: () => renderRuns(views.runs, api, viewer),
    sessions: () => renderSessions(views.sessions, api),
    browsers: () => renderBrowsers(views.browsers, api),
    profiles: () => renderProfiles(views.profiles, api),
    models: () => renderModels(views.models, api),
    diagnostics: () => renderDiagnostics(views.diagnostics, api),
    proxies: () => renderProxies(views.proxies, api),
    extensions: () => renderExtensions(views.extensions, api),
    integrations: () => renderIntegrations(views.integrations, api),
    approvals: () => renderApprovals(views.approvals, api),
    audit: () => renderAudit(views.audit, api),
    teams: () => renderTeams(views.teams, api),
    workspaces: () => renderWorkspaces(views.workspaces, api),
    workflows: () => renderWorkflows(views.workflows, api),
    recordings: () => renderRecordings(views.recordings, api),
  };
  for (const section of Object.values(views)) app.append(section);

  for (const view of Object.keys(views) as ViewId[]) {
    const a = document.createElement("a");
    a.href = `#/${view}`;
    a.dataset.view = view;
    a.textContent = labelFor(view);
    nav.append(a);
  }

  let connected = false;
  const navigate = (view: ViewId): void => {
    renderView(view, views);
    for (const a of nav.querySelectorAll("a")) {
      a.classList.toggle("active", (a as HTMLAnchorElement).dataset.view === view);
    }
    // The viewer WS lives while a section hosting it is visible.
    const viewerVisible = view === "overview" || view === "runs";
    if (viewerVisible && !connected) {
      viewer.connect();
      connected = true;
    } else if (!viewerVisible && connected) {
      viewer.disconnect();
      connected = false;
    }
    void loaders[view]();
  };

  window.addEventListener("hashchange", () => navigate(viewFromHash(window.location.hash)));
  navigate(viewFromHash(window.location.hash));
}

void wireControlPlane();
void bootstrap();
