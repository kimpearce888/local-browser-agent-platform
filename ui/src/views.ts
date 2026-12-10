/**
 * View renderers for the Local Web Control Plane (M1-10, ADR-020).
 * Each view fetches its own read-model endpoint and renders explicit
 * loading / error / empty / data states. Mutation affordances are REAL
 * since M7-08 (profiles, runs, sessions) — M9-01 extends that to the
 * proxy, extension, integration/webhook, approval/secret, and IAM
 * surfaces. Server refusals render inline (the server is the law);
 * there are no disabled placeholders anywhere.
 */
import type { ControlPlaneApi } from "./controlPlane";
import type { Check, HarSummary, RecordingRow, ScheduleRow, WorkflowExecutionRow, WorkflowRow } from "./controlPlane";
import { aggregateOverview, formatJudgement, summarizeDeliveries, type ViewId, type WizardState, wizardFromDiagnostics } from "./lib/control";
import {
  ViewerClient,
  drawFrame,
  leaseStatus,
  mouseEventToInput,
  wheelEventToInput,
  type LeaseState,
  type ServerMessage,
} from "./viewer";

function el<K extends keyof HTMLElementTagNameMap>(tag: K, cls?: string): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (cls) node.className = cls;
  return node;
}

function text(node: HTMLElement, content: string): void {
  node.textContent = content;
}

function setStateMessage(container: HTMLElement, message: string, kind: "loading" | "error" | "empty"): void {
  container.replaceChildren();
  const note = el("p", `state-note ${kind}`);
  text(note, message);
  container.append(note);
}

/**
 * M7-08: a REAL mutation affordance — a labeled form row whose button
 * calls the API and re-renders the view. Server refusals render (the
 * server is the law), no disabled placeholders anywhere.
 */
function mutationRow(
  label: string,
  fields: Array<{ key: string; placeholder: string; value?: string }>,
  submitLabel: string,
  action: (values: Record<string, string>) => Promise<string>,
  onDone: () => void,
): HTMLElement {
  const wrap = el("p", "mutation-row");
  const inputs: Record<string, HTMLInputElement> = {};
  for (const f of fields) {
    const input = el("input");
    input.type = "text";
    input.placeholder = f.placeholder;
    input.value = f.value ?? "";
    inputs[f.key] = input;
    wrap.append(input);
  }
  const feedback = el("span", "mutation-feedback");
  const btn = el("button");
  btn.type = "button";
  text(btn, submitLabel);
  btn.addEventListener("click", () => {
    btn.disabled = true;
    const values: Record<string, string> = {};
    for (const [k, input] of Object.entries(inputs)) values[k] = input.value.trim();
    void action(values)
      .then((message) => {
        text(feedback, ` ${message}`);
        wrap.append(feedback);
        btn.disabled = false;
        onDone();
      })
      .catch((err: unknown) => {
        text(feedback, ` ${String(err)}`);
        wrap.append(feedback);
        btn.disabled = false;
      });
  });
  const lbl = el("strong");
  text(lbl, label);
  wrap.append(lbl, btn);
  return wrap;
}

/**
 * M9-01: a per-row action button (delete/health/toggle/decide) with the
 * same inline-feedback contract as mutationRow — server refusals render.
 */
function rowAction(label: string, action: () => Promise<string>): HTMLButtonElement {
  const btn = el("button", "row-action");
  btn.type = "button";
  text(btn, label);
  btn.addEventListener("click", () => {
    btn.disabled = true;
    void action()
      .then((message) => {
        text(btn, `${label} — ${message}`);
        btn.disabled = false;
      })
      .catch((err: unknown) => {
        text(btn, `${label} — ${String(err)}`);
        btn.disabled = false;
      });
  });
  return btn;
}

function statusBadge(status: Check["status"]): HTMLElement {
  const badge = el("span", `badge badge-${status}`);
  text(badge, status);
  return badge;
}

function kvTable(rows: Array<[string, string | number | boolean | null]>): HTMLElement {
  const table = el("table", "kv");
  const body = el("tbody");
  for (const [k, v] of rows) {
    const tr = el("tr");
    const th = el("th");
    text(th, k);
    const td = el("td");
    text(td, v === null ? "—" : String(v));
    tr.append(th, td);
    body.append(tr);
  }
  table.append(body);
  return table;
}

// ------------------------------------------------------------- diagnostics

function renderChecks(target: HTMLElement, checks: Check[]): void {
  target.replaceChildren();
  for (const check of checks) {
    const row = el("div", `check check-${check.status}`);
    const head = el("div", "check-head");
    const label = el("strong");
    text(label, check.label);
    const req = el("span", "req");
    text(req, check.required ? "required" : "optional");
    head.append(label, statusBadge(check.status), req);
    const detail = el("div", "check-detail");
    text(detail, check.detail);
    row.append(head, detail);
    target.append(row);
  }
}

export async function renderDiagnostics(container: HTMLElement, api: ControlPlaneApi): Promise<void> {
  setStateMessage(container, "Running local checks…", "loading");
  try {
    const diag = await api.diagnostics();
    const headline = el("p");
    text(headline, diag.ready ? "All required checks pass — platform ready." : "Required checks outstanding — see the Setup Wizard.");
    const checks = el("div", "checks");
    renderChecks(checks, diag.checks);
    container.replaceChildren(headline, checks);
  } catch (err) {
    setStateMessage(container, `Diagnostics unavailable: ${String(err)}`, "error");
  }
}

// ------------------------------------------------------------------ wizard

export async function renderWizard(container: HTMLElement, api: ControlPlaneApi): Promise<void> {
  setStateMessage(container, "Loading setup state…", "loading");
  let wizard: WizardState;
  try {
    wizard = wizardFromDiagnostics(await api.diagnostics());
  } catch (err) {
    setStateMessage(container, `Setup state unavailable: ${String(err)}`, "error");
    return;
  }
  const draw = (): void => {
    const list = el("ol", "wizard-steps");
    wizard.steps.forEach((step) => {
      const li = el("li", `wizard-step ${step.index === wizard.cursor ? "current" : ""}`);
      const head = el("div", "check-head");
      const label = el("strong");
      text(label, step.check.label);
      head.append(label, statusBadge(step.check.status));
      const detail = el("div", "check-detail");
      text(detail, step.blocked ? `${step.check.detail} — resolve before continuing.` : step.check.detail);
      li.append(head, detail);
      list.append(li);
    });
    const banner = el("p", "wizard-banner");
    text(
      banner,
      wizard.completed
        ? "Setup complete — the platform is ready for the M1-11 acceptance flow."
        : `Blocked at step ${wizard.cursor + 1} — resolve the highlighted check, then re-run.`,
    );
    const rerun = el("button");
    rerun.type = "button";
    text(rerun, "Re-run checks");
    rerun.addEventListener("click", () => void renderWizard(container, api));
    container.replaceChildren(banner, list, rerun);
  };
  draw();
}

// ---------------------------------------------------------------- overview

export async function renderOverview(
  container: HTMLElement,
  api: ControlPlaneApi,
  viewerTarget: HTMLElement,
): Promise<void> {
  setStateMessage(container, "Aggregating platform state…", "loading");
  try {
    const [diagnostics, profiles, runs, sessions, models] = await Promise.all([
      api.diagnostics().catch(() => null),
      api.profiles().then((r) => r.profiles).catch(() => []),
      api.runs(undefined, 200).then((r) => r.runs).catch(() => []),
      api.sessions().then((r) => r.sessions).catch(() => []),
      api.models().then((r) => r.providers).catch(() => []),
    ]);
    const ov = aggregateOverview({ diagnostics, profiles, runs, sessions, providers: models });
    const cards = el("div", "cards");
    const cardData: Array<[string, string | number]> = [
      ["Profiles", ov.profiles],
      ["Runs", ov.runs],
      ["Runs done", ov.runsDone],
      ["Successful (judged)", ov.runsSuccessful ?? "—"],
      ["Sessions", ov.sessions],
      ["Model providers", `${ov.modelsReachable}/${ov.modelsTotal}`],
      ["Setup", ov.ready === null ? "unknown" : ov.ready ? "complete" : "incomplete"],
    ];
    for (const [label, value] of cardData) {
      const card = el("div", "card");
      const v = el("strong");
      text(v, String(value));
      const l = el("span");
      text(l, label);
      card.append(v, l);
      cards.append(card);
    }
    const headline = el("p");
    text(headline, ov.headline);
    container.replaceChildren(headline, cards);
    // Overview hosts the live preview panel (Runs & Live Viewer entry).
    container.append(el("h2", "section-h"), viewerTarget);
  } catch (err) {
    setStateMessage(container, `Overview unavailable: ${String(err)}`, "error");
  }
}

// ---------------------------------------------------------------- profiles

export async function renderProfiles(container: HTMLElement, api: ControlPlaneApi): Promise<void> {
  setStateMessage(container, "Loading profiles…", "loading");
  let rows;
  try {
    rows = (await api.profiles()).profiles;
  } catch (err) {
    setStateMessage(container, `Profiles unavailable: ${String(err)}`, "error");
    return;
  }
  if (rows.length === 0) {
    setStateMessage(container, "No profiles yet — create the first one below.", "empty");
    container.append(
      mutationRow(
        "New profile",
        [{ key: "name", placeholder: "profile name (default: profile)" }],
        "Create",
        async (values) => {
          const created = await api.createProfile(values.name || "profile");
          return `profile ${created.id} created`;
        },
        () => void renderProfiles(container, api),
      ),
    );
    return;
  }
  const table = el("table", "data");
  const head = el("tr");
  for (const h of ["Name", "Version", "Kind", "Live sessions", "Last used"]) {
    const th = el("th");
    text(th, h);
    head.append(th);
  }
  table.append(head);
  for (const p of rows) {
    const tr = el("tr");
    for (const cell of [p.name, p.current_version, p.chrome_kind, p.live_sessions, p.last_used_at ?? "never"]) {
      const td = el("td");
      text(td, String(cell));
      tr.append(td);
    }
    table.append(tr);
  }
  container.replaceChildren(
    table,
    mutationRow(
      "New profile",
      [{ key: "name", placeholder: "profile name (default: profile)" }],
      "Create",
      async (values) => {
        const created = await api.createProfile(values.name || "profile");
        return `profile ${created.id} created`;
      },
      () => void renderProfiles(container, api),
    ),
  );
}

// ---------------------------------------------------------------- sessions

export async function renderSessions(container: HTMLElement, api: ControlPlaneApi): Promise<void> {
  setStateMessage(container, "Loading sessions…", "loading");
  let rows;
  try {
    rows = (await api.sessions()).sessions;
  } catch (err) {
    setStateMessage(container, `Sessions unavailable: ${String(err)}`, "error");
    return;
  }
  if (rows.length === 0) {
    setStateMessage(container, "No profile sessions recorded yet.", "empty");
    return;
  }
  const table = el("table", "data");
  const head = el("tr");
  for (const h of ["Session", "Profile", "Snapshot version", "Used at", "Actions"]) {
    const th = el("th");
    text(th, h);
    head.append(th);
  }
  table.append(head);
  for (const s of rows) {
    const tr = el("tr");
    for (const cell of [s.session_id, s.profile_id, s.snapshot_version, s.used_at]) {
      const td = el("td");
      text(td, String(cell));
      tr.append(td);
    }
    // M9-03: the share capability (M2-07). "share" probes first — the
    // null wire answer is the honest "never shared", so the same action
    // enables or reports; "revoke" PUTs isActive=false and 404s
    // honestly on a never-created share.
    const actions = el("td");
    actions.append(
      rowAction("share", async () => {
        const existing = await api.sessionShare(s.session_id);
        if (existing && existing.isActive) {
          return `already live → ${existing.shareUrl} (${existing.viewCount} views)`;
        }
        const enabled = await api.enableShare(s.session_id);
        return `capability live → ${enabled.shareUrl}`;
      }),
      rowAction("revoke", async () => {
        await api.revokeShare(s.session_id);
        void renderSessions(container, api);
        return "revoked — the URL is dead for new viewers";
      }),
    );
    tr.append(actions);
    table.append(tr);
  }
  const note = setStateNote(
    "Share is a capability URL (M2-07): anyone holding it can view the session page; viewCount bumps only when the public share page renders.",
  );
  container.replaceChildren(table, note);
}

// -------------------------------------------------------------------- runs

export async function renderRuns(
  container: HTMLElement,
  api: ControlPlaneApi,
  viewer: ViewerHandles,
): Promise<void> {
  const viewerTarget = viewer.target;
  const viewerHandles = viewer;
  setStateMessage(container, "Loading runs…", "loading");
  let runs;
  try {
    runs = (await api.runs(undefined, 50)).runs;
  } catch (err) {
    setStateMessage(container, `Runs unavailable: ${String(err)}`, "error");
    return;
  }
  const wrap = el("div");
  if (runs.length === 0) {
    const empty = el("p", "state-note empty");
    text(empty, "No runs recorded yet — run creation arrives with the M1-11 acceptance flow.");
    wrap.append(empty);
  } else {
    const table = el("table", "data");
    const head = el("tr");
    for (const h of ["Run", "Status", "Done", "Successful", "Judgement", "Updated", "Actions"]) {
      const th = el("th");
      text(th, h);
      head.append(th);
    }
    table.append(head);
    for (const r of runs) {
      const tr = el("tr");
      for (const cell of [
        r.id,
        r.run_status,
        r.is_done ? "yes" : "no",
        r.is_successful === null ? "—" : r.is_successful ? "yes" : "no",
        // M9-04: the M7-02a judge verdict, verbatim — "—" when the
        // judge never ran (LBAP_INDEPENDENT_JUDGE off).
        formatJudgement(r.judgement),
        r.updated_at,
      ]) {
        const td = el("td");
        text(td, String(cell));
        tr.append(td);
      }
      // M10-05: watch THIS run's session — the canvas WS retargets to
      // the session-scoped stream (the server sends an honest error
      // frame when the session owns no live tree).
      const actions = el("td");
      actions.append(
        rowAction("watch", async () => {
          viewerHandles.watchSession(r.session_id);
          return `watching session ${r.session_id.slice(0, 13)}…`;
        }),
      );
      tr.append(actions);
      table.append(tr);
    }
    wrap.append(table);
  }
  wrap.append(
    el("h2", "section-h"),
    viewerTarget,
    mutationRow(
      "New run",
      [
        { key: "task", placeholder: "task for the agent" },
        { key: "model", placeholder: "model (default bu-4.0-mini)", value: "" },
      ],
      "Create run",
      async (values) => {
        if (!values.task) throw new Error("task is required");
        const created = await api.createRun(values.task, values.model || undefined);
        return `run ${created.id ?? created.sessionId ?? "created"} accepted`;
      },
      () => void renderRuns(container, api, viewerHandles),
    ),
  );
  container.replaceChildren(wrap);
}

// ---------------------------------------------------------------- browsers

export async function renderBrowsers(container: HTMLElement, api: ControlPlaneApi): Promise<void> {
  setStateMessage(container, "Loading browser facts…", "loading");
  let browsers;
  try {
    browsers = await api.browsers();
  } catch (err) {
    setStateMessage(container, `Browser facts unavailable: ${String(err)}`, "error");
    return;
  }
  const banner = el("p");
  text(
    banner,
    browsers.found
      ? `Chromium found at ${browsers.executable}`
      : "Chromium not installed yet — setup can install the pinned build.",
  );
  const facts = kvTable([
    ["Executable", browsers.executable],
    ["Cache root", browsers.cache_root],
    ["Default headless", browsers.defaults.headless],
    ["Viewport", `${browsers.defaults.viewport.width}x${browsers.defaults.viewport.height}`],
    ["Download available", browsers.download_available],
  ]);
  container.replaceChildren(
    banner,
    facts,
    mutationRow(
      "Launch browser session",
      [{ key: "task", placeholder: "what the session is for" }],
      "Launch",
      async (values) => {
        const created = await api.launchBrowser(values.task || "interactive session");
        return `session ${created.id} launching`;
      },
      () => void renderBrowsers(container, api),
    ),
  );
}

// ------------------------------------------------------------------ models

export async function renderModels(container: HTMLElement, api: ControlPlaneApi): Promise<void> {
  setStateMessage(container, "Discovering models…", "loading");
  let providers;
  try {
    providers = (await api.models()).providers;
  } catch (err) {
    setStateMessage(container, `Model discovery unavailable: ${String(err)}`, "error");
    return;
  }
  const wrap = el("div");
  for (const p of providers) {
    const section = el("div", "provider");
    const head = el("div", "check-head");
    const label = el("strong");
    text(label, p.provider);
    const badge = el("span", `badge badge-${p.reachable ? "ok" : "warn"}`);
    text(badge, p.reachable ? "reachable" : "unreachable");
    head.append(label, badge);
    section.append(head);
    if (p.models.length === 0) {
      const note = el("div", "check-detail");
      text(note, p.detail ?? "no models listed");
      section.append(note);
    } else {
      const table = el("table", "data");
      const headRow = el("tr");
      for (const h of ["Model", "Type", "Context", "Vision", "Loaded"]) {
        const th = el("th");
        text(th, h);
        headRow.append(th);
      }
      table.append(headRow);
      for (const m of p.models) {
        const tr = el("tr");
        for (const cell of [m.model_id, m.model_type, m.ctx_tokens ?? "—", m.vision ? "yes" : "no", m.loaded ? "yes" : "no"]) {
          const td = el("td");
          text(td, String(cell));
          tr.append(td);
        }
        table.append(tr);
      }
      section.append(table);
    }
    wrap.append(section);
  }
  const note = el("p", "state-note empty");
  text(note, "Qualification runs are recorded in Runs (judgement fields) once the M1-11 flow exists.");
  wrap.append(note);
  container.replaceChildren(wrap);
}

// ------------------------------------------------------------------ agents

export async function renderAgents(container: HTMLElement, api: ControlPlaneApi): Promise<void> {
  setStateMessage(container, "Loading agent contract…", "loading");
  let agents;
  try {
    agents = await api.agents();
  } catch (err) {
    setStateMessage(container, `Agent contract unavailable: ${String(err)}`, "error");
    return;
  }
  const clamp = agents.contract.clamp;
  const facts = kvTable([
    ["Roles", agents.contract.roles.join(", ")],
    ["Dialects", agents.contract.dialects.join(", ")],
    ["Context overhead factor", clamp.context_overhead_factor],
    ["Context safety factor", clamp.context_safety_factor],
    ["browser-use max context chars", clamp.browser_use_default_max_context_chars],
    ["Worker modules", agents.contract.worker_modules.length],
  ]);
  const modules = el("p", "check-detail");
  text(modules, agents.contract.worker_modules.join(" · "));
  const note = el("p");
  text(note, agents.note);
  container.replaceChildren(facts, el("h3"), modules, note);
}

// ---------------------------------------------------- runs & live viewer glue

export interface ViewerHandles {
  client: ViewerClient;
  target: HTMLElement;
  connect: () => void;
  disconnect: () => void;
  /** M10-05: retarget the canvas WS to a SESSION-scoped stream (null =
   * the honest detached trunk). Reconnects when already open. */
  watchSession: (sessionId: string | null) => void;
}

export function buildViewer(): ViewerHandles {
  const target = el("section", "viewer-panel");
  const status = el("p", "viewer-status");
  text(status, "Idle — nobody controls");
  const canvas = el("canvas", "viewer-canvas");
  canvas.width = 1280;
  canvas.height = 720;
  canvas.tabIndex = 0;
  const ariaLabel = document.createAttribute("aria-label");
  ariaLabel.value = "Live browser view";
  canvas.setAttributeNode(ariaLabel);
  const take = el("button");
  take.type = "button";
  text(take, "Take control");
  const release = el("button");
  release.type = "button";
  release.disabled = true;
  text(release, "Return to agent");
  const native = el("button");
  native.type = "button";
  text(native, "Open native window");
  target.append(status, canvas, take, release, native);
  // M7-08: REAL human input — pointer, wheel, and keyboard events map
  // to the viewer protocol and are dispatched server-side ONLY while
  // the human holds the control lease (the server is the law).
  const sendPointer = (ev: PointerEvent): void => {
    if (ev.type === "mousemove" && ev.buttons === 0) return;
    client.send({ kind: "input", input: mouseEventToInput(canvas, ev) });
  };
  canvas.addEventListener("pointerdown", sendPointer);
  canvas.addEventListener("pointerup", sendPointer);
  canvas.addEventListener("pointermove", sendPointer);
  canvas.addEventListener("click", sendPointer);
  canvas.addEventListener("wheel", (ev) => {
    ev.preventDefault();
    client.send({ kind: "input", input: wheelEventToInput(canvas, ev) });
  }, { passive: false });
  canvas.addEventListener("keydown", (ev) => {
    if (ev.key.length === 1) {
      client.send({ kind: "input", input: { type: "insert_text", text: ev.key } });
    } else {
      client.send({
        kind: "input",
        input: { type: "key", event_type: ev.type, key: ev.key, code: ev.code },
      });
    }
  });

  const proto = window.location.protocol === "https:" ? "wss" : "ws";
  const client = new ViewerClient(`${proto}://${window.location.host}/api/v1/viewer/local`);
  // M10-05: the watched session (null = the detached trunk). The native
  // window opens the SAME session's /live page — never the dead /local one.
  let watchedSession: string | null = null;
  const watchSession = (sessionId: string | null): void => {
    watchedSession = sessionId;
    client.close();
    client.url = `${proto}://${window.location.host}/api/v1/viewer/${
      sessionId ?? "local"
    }/stream`;
    client.connect();
  };
  native.addEventListener("click", () => {
    window.open(
      `/api/v1/viewer/${watchedSession ?? "local"}/live`,
      "_blank",
      "width=1280,height=800",
    );
  });
  client.onMessage((msg: ServerMessage) => {
    if (msg.kind === "lease") {
      const state: LeaseState = { controller: msg.controller, viewportLocked: msg.viewport_locked === true };
      text(status, leaseStatus(state));
      take.disabled = state.controller === "human";
      release.disabled = state.controller !== "human";
      canvas.style.pointerEvents = state.controller === "human" ? "auto" : "none";
      canvas.style.outline = state.controller === "human" ? "2px solid #2b6cb0" : "none";
    } else if (msg.kind === "frame") {
      void drawFrame(canvas, msg.data_base64);
    } else if (msg.kind === "error") {
      text(status, `Viewer: ${msg.message}`);
    }
  });
  take.addEventListener("click", () => client.takeControl());
  release.addEventListener("click", () => client.release());
  return {
    client,
    target,
    connect: () => client.connect(),
    disconnect: () => client.close(),
    watchSession,
  };
}

export function renderView(
  view: ViewId,
  views: Record<ViewId, HTMLElement>,
): void {
  for (const [id, node] of Object.entries(views)) {
    (node as HTMLElement).hidden = id !== view;
  }
}

// ----------------------------------------------------------------- M9-01
// The five remaining spec pages (TODO M7-08 page list + the QA report's
// honest mapping note): every surface below sits on a REAL backend route
// that shipped in M7-04..M7-07 and M3/M5 — the UI now catches up.

// ---------------------------------------------------------------- proxies

export async function renderProxies(container: HTMLElement, api: ControlPlaneApi): Promise<void> {
  setStateMessage(container, "Loading proxy providers…", "loading");
  let items;
  try {
    items = (await api.proxyProviders()).items;
  } catch (err) {
    setStateMessage(container, `Proxy providers unavailable: ${String(err)}`, "error");
    return;
  }
  const table = el("table", "data");
  const head = el("tr");
  for (const h of ["Name", "Kind", "URL", "Status", "Latency ms", "Cost/GB ¢", "Actions"]) {
    const th = el("th");
    text(th, h);
    head.append(th);
  }
  table.append(head);
  for (const p of items) {
    const tr = el("tr");
    for (const cell of [p.name, p.kind, p.url, p.status, p.latencyMs, p.costPerGbCents]) {
      const td = el("td");
      text(td, String(cell));
      tr.append(td);
    }
    const actions = el("td");
    actions.append(
      rowAction("health", () =>
        api
          .checkProxyProviderHealth(p.id)
          .then((h) => `${h.status}${h.error ? ` — ${h.error}` : ` (${h.latencyMs}ms)`}`),
      ),
      rowAction("delete", () =>
        api.deleteProxyProvider(p.id).then(() => {
          void renderProxies(container, api);
          return "deleted";
        }),
      ),
    );
    tr.append(actions);
    table.append(tr);
  }
  container.replaceChildren(
    items.length === 0 ? setStateNote("No proxy providers yet — direct connection is the local default.") : table,
    mutationRow(
      "New provider",
      [
        { key: "name", placeholder: "provider name" },
        { key: "kind", placeholder: "kind: http|https|socks5 (default http)" },
        { key: "url", placeholder: "http://user:pass@host:port" },
        { key: "username", placeholder: "username (optional)" },
        { key: "password", placeholder: "password (optional)" },
      ],
      "Create",
      async (values) => {
        const created = await api.createProxyProvider({
          name: values.name || "provider",
          kind: values.kind || "http",
          url: values.url,
          username: values.username,
          password: values.password,
        });
        return `provider ${created.id} created`;
      },
      () => void renderProxies(container, api),
    ),
  );
}

// ---------------------------------------------- extensions + stealth card

export async function renderExtensions(container: HTMLElement, api: ControlPlaneApi): Promise<void> {
  setStateMessage(container, "Loading extensions…", "loading");
  let list;
  let stealth;
  const stealthErrors: string[] = [];
  try {
    list = await api.extensions();
  } catch (err) {
    setStateMessage(container, `Extensions unavailable: ${String(err)}`, "error");
    return;
  }
  try {
    stealth = await api.stealth();
  } catch (err) {
    stealthErrors.push(String(err));
  }
  const parts: HTMLElement[] = [];
  if (stealth) {
    const card = el("div", "card");
    const l = el("span");
    text(
      l,
      `Stealth backend: ${stealth.kind} (${stealth.origin}) — locale ${stealth.fingerprint.locale}, tz ${stealth.fingerprint.timezoneId}, viewport ${stealth.fingerprint.viewport[0]}x${stealth.fingerprint.viewport[1]}`,
    );
    card.append(l);
    const note = el("p", "state-note empty");
    text(note, stealth.honestNote);
    card.append(note);
    parts.push(card);
  } else if (stealthErrors.length > 0) {
    const card = el("div", "card");
    text(card, `Stealth descriptor unavailable: ${stealthErrors[0]}`);
    parts.push(card);
  }
  const table = el("table", "data");
  const head = el("tr");
  for (const h of ["Name", "Version", "Created", "Actions"]) {
    const th = el("th");
    text(th, h);
    head.append(th);
  }
  table.append(head);
  for (const e of list.items) {
    const tr = el("tr");
    for (const cell of [e.name, e.version, e.createdAt]) {
      const td = el("td");
      text(td, String(cell));
      tr.append(td);
    }
    const actions = el("td");
    actions.append(
      rowAction(e.enabled ? "disable" : "enable", () =>
        api
          .setExtensionEnabled(e.id, !e.enabled)
          .then(() => {
            void renderExtensions(container, api);
            return e.enabled ? "disabled" : "enabled";
          }),
      ),
      rowAction("delete", () =>
        api.deleteExtension(e.id).then(() => {
          void renderExtensions(container, api);
          return "deleted";
        }),
      ),
    );
    tr.append(actions);
    table.append(tr);
  }
  parts.push(
    list.totalItems === 0 ? setStateNote("No MV3 extensions uploaded yet.") : table,
    uploadExtensionRow(container, api),
  );
  container.replaceChildren(...parts);
}

function uploadExtensionRow(container: HTMLElement, api: ControlPlaneApi): HTMLElement {
  const wrap = el("p", "mutation-row");
  const file = el("input");
  file.type = "file";
  file.accept = ".zip";
  const feedback = el("span", "mutation-feedback");
  const lbl = el("strong");
  text(lbl, "Upload MV3 zip");
  const btn = el("button");
  btn.type = "button";
  text(btn, "Upload");
  btn.addEventListener("click", () => {
    const picked = file.files?.[0];
    if (!picked) {
      text(feedback, " pick a .zip first");
      wrap.append(feedback);
      return;
    }
    btn.disabled = true;
    void api
      .uploadExtension(picked)
      .then((created) => {
        text(feedback, ` extension ${created.name} v${created.version} uploaded`);
        wrap.append(feedback);
        btn.disabled = false;
        void renderExtensions(container, api);
      })
      .catch((err: unknown) => {
        text(feedback, ` ${String(err)}`);
        wrap.append(feedback);
        btn.disabled = false;
      });
  });
  wrap.append(lbl, file, btn);
  return wrap;
}

// -------------------------------------------- integrations + webhooks

export async function renderIntegrations(container: HTMLElement, api: ControlPlaneApi): Promise<void> {
  setStateMessage(container, "Loading integrations & webhooks…", "loading");
  let catalog;
  let hooks;
  try {
    [catalog, hooks] = await Promise.all([api.integrations(), api.webhooks()]);
  } catch (err) {
    setStateMessage(container, `Integrations & webhooks unavailable: ${String(err)}`, "error");
    return;
  }
  const parts: HTMLElement[] = [];
  const catTitle = el("h2", "section-h");
  text(catTitle, "Integration catalog (OAuth2+PKCE, env-configured contract)");
  const cat = el("table", "data");
  const catHead = el("tr");
  for (const h of ["Provider", "Category", "Auth", "Connected", "Actions"]) {
    const th = el("th");
    text(th, h);
    catHead.append(th);
  }
  cat.append(catHead);
  for (const i of catalog.integrations) {
    const tr = el("tr");
    for (const cell of [i.display_name, i.category, i.auth_type, i.is_connected ? "yes" : "no"]) {
      const td = el("td");
      text(td, String(cell));
      tr.append(td);
    }
    const actions = el("td");
    if (i.is_connected) {
      actions.append(
        rowAction("disconnect", () =>
          api.disconnectIntegration(i.provider).then(() => {
            void renderIntegrations(container, api);
            return "disconnected";
          }),
        ),
      );
    } else {
      const td = el("span");
      text(td, "connect via POST /authorize (env-configured OAuth contract)");
      actions.append(td);
    }
    tr.append(actions);
    cat.append(tr);
  }
  parts.push(catTitle, cat);

  const hookHead = el("h2", "section-h");
  text(hookHead, "Signed outbound webhooks");
  parts.push(hookHead);
  if (hooks.items.length === 0) {
    parts.push(setStateNote("No webhooks registered yet."));
  } else {
    for (const w of hooks.items) {
      const section = el("div", "card");
      const head = el("div", "check-head");
      const label = el("strong");
      text(label, `${w.format} → ${w.url}`);
      const badge = el("span", `badge badge-${w.enabled ? "ok" : "warn"}`);
      text(badge, w.enabled ? "enabled" : "disabled");
      const secret = el("span");
      text(secret, w.hasSecret ? "HMAC secret set" : "no secret (unsigned)");
      head.append(label, badge, secret);
      section.append(head);
      const actions = el("p", "mutation-row");
      actions.append(
        rowAction(w.enabled ? "disable" : "enable", () =>
          api.setWebhookEnabled(w.id, !w.enabled).then(() => {
            void renderIntegrations(container, api);
            return w.enabled ? "disabled" : "enabled";
          }),
        ),
        rowAction("test", () => api.testWebhook(w.id).then(() => "test event dispatched")),
        rowAction("delete", () =>
          api.deleteWebhook(w.id).then(() => {
            void renderIntegrations(container, api);
            return "deleted";
          }),
        ),
      );
      section.append(actions);
      try {
        const ledger = await api.webhookDeliveries(w.id);
        const summary = summarizeDeliveries(ledger.items);
        const line = el("p", "state-note empty");
        text(
          line,
          `deliveries: ${summary.delivered} delivered · ${summary.failed} failed (retry scheduled) · ${summary.pending} pending — of ${summary.total}`,
        );
        section.append(line);
        const dt = el("table", "data");
        const dh = el("tr");
        for (const h of ["Event", "Status", "Attempts", "Response", "Last error"]) {
          const th = el("th");
          text(th, h);
          dh.append(th);
        }
        dt.append(dh);
        for (const d of ledger.items.slice(0, 10)) {
          const tr = el("tr");
          for (const cell of [d.event, d.status, d.attempts, d.responseCode ?? "—", d.lastError ?? "—"]) {
            const td = el("td");
            text(td, String(cell));
            tr.append(td);
          }
          dt.append(tr);
        }
        section.append(dt);
      } catch (err) {
        const line = el("p", "state-note error");
        text(line, `delivery ledger unavailable: ${String(err)}`);
        section.append(line);
      }
      parts.push(section);
    }
  }
  parts.push(
    mutationRow(
      "New webhook",
      [
        { key: "url", placeholder: "https://receiver.example/hook" },
        { key: "secret", placeholder: "HMAC secret (optional but recommended)" },
      ],
      "Create",
      async (values) => {
        const created = await api.createWebhook(values.url, values.secret || undefined);
        return `webhook ${created.id} created`;
      },
      () => void renderIntegrations(container, api),
    ),
  );
  container.replaceChildren(...parts);
}

// ----------------------------------------------- approvals + secrets

export async function renderApprovals(container: HTMLElement, api: ControlPlaneApi): Promise<void> {
  setStateMessage(container, "Approvals are listed per run — enter a run id.", "loading");
  const runRow = el("p", "mutation-row");
  const runInput = el("input");
  runInput.type = "text";
  runInput.placeholder = "run id (list approvals for that run)";
  const runBtn = el("button");
  runBtn.type = "button";
  text(runBtn, "List approvals");
  const runFeedback = el("span", "mutation-feedback");
  const results = el("div");
  runBtn.addEventListener("click", () => {
    const runId = runInput.value.trim();
    if (!runId) {
      text(runFeedback, " a run id is required");
      runRow.append(runFeedback);
      return;
    }
    results.replaceChildren();
    void api
      .approvalsForRun(runId)
      .then(({ approvals }) => {
        if (approvals.length === 0) {
          results.append(setStateNote("No approval requests recorded for this run."));
          return;
        }
        const table = el("table", "data");
        const head = el("tr");
        for (const h of ["Action", "Status", "Created", "Actions"]) {
          const th = el("th");
          text(th, h);
          head.append(th);
        }
        table.append(head);
        for (const a of approvals) {
          const tr = el("tr");
          for (const cell of [a.action_kind, a.status, a.created_at]) {
            const td = el("td");
            text(td, String(cell));
            tr.append(td);
          }
          const actions = el("td");
          if (a.status === "pending") {
            actions.append(
              rowAction("grant", () =>
                api.grantApproval(a.id).then(() => {
                  runBtn.click();
                  return "granted";
                }),
              ),
              rowAction("deny", () =>
                api.denyApproval(a.id).then(() => {
                  runBtn.click();
                  return "denied";
                }),
              ),
            );
          } else {
            const decided = el("span");
            text(decided, "terminal");
            actions.append(decided);
          }
          tr.append(actions);
          table.append(tr);
        }
        results.append(table);
      })
      .catch((err: unknown) => {
        results.append(setStateNote(`Approvals unavailable: ${String(err)}`, "error"));
      });
  });
  runRow.append(runInput, runBtn);
  container.replaceChildren(runRow, results);

  const secretHead = el("h2", "section-h");
  text(secretHead, "Secrets vault (metadata only — values never leave the vault)");
  let secrets;
  try {
    secrets = (await api.secrets()).secrets;
  } catch (err) {
    container.append(el("h2", "section-h"), setStateNote(`Secrets unavailable: ${String(err)}`, "error"));
    return;
  }
  const parts: HTMLElement[] = [secretHead];
  if (secrets.length === 0) {
    parts.push(setStateNote("Vault is empty — create the first secret below."));
  } else {
    const table = el("table", "data");
    const head = el("tr");
    for (const h of ["Name", "Kind", "Domain binding", "Updated", "Actions"]) {
      const th = el("th");
      text(th, h);
      head.append(th);
    }
    table.append(head);
    for (const s of secrets) {
      const tr = el("tr");
      for (const cell of [s.name, s.kind, s.domain_binding ?? "—", s.updated_at]) {
        const td = el("td");
        text(td, String(cell));
        tr.append(td);
      }
      const actions = el("td");
      actions.append(
        rowAction("delete", () =>
          api.deleteSecret(s.id).then(() => {
            void renderApprovals(container, api);
            return "deleted";
          }),
        ),
      );
      tr.append(actions);
      table.append(tr);
    }
    parts.push(table);
  }
  parts.push(
    mutationRow(
      "New secret",
      [
        { key: "name", placeholder: "secret name" },
        { key: "kind", placeholder: "kind: credential|totp|opaque (default opaque)" },
        { key: "value", placeholder: "secret value (sealed into the vault)" },
      ],
      "Create",
      async (values) => {
        const created = await api.createSecret(values.name, values.kind || "opaque", values.value);
        return `secret ${created.id ?? ""} created`.trim();
      },
      () => void renderApprovals(container, api),
    ),
  );
  container.append(...parts);
}

function setStateNote(message: string, kind: "empty" | "error" = "empty"): HTMLElement {
  const note = el("p", `state-note ${kind}`);
  text(note, message);
  return note;
}

// ------------------------------------------------------------- audit/IAM

export async function renderAudit(container: HTMLElement, api: ControlPlaneApi): Promise<void> {
  setStateMessage(container, "Checking IAM identity & audit chain…", "loading");
  const parts: HTMLElement[] = [];
  try {
    const me = await api.iamMe();
    const card = el("div", "card");
    const head = el("div", "check-head");
    const label = el("strong");
    text(label, me.user.email);
    const badge = el("span", `badge badge-${me.user.platform_admin ? "ok" : "warn"}`);
    text(badge, me.user.platform_admin ? "platform admin" : "member");
    head.append(label, badge);
    card.append(head);
    const line = el("p", "state-note empty");
    text(
      line,
      `token "${me.token.name}" — scopes: ${me.token.scopes.join(", ") || "(none)"}`,
    );
    card.append(line);
    parts.push(card);
  } catch (err) {
    const card = el("div", "card");
    text(
      card,
      `IAM identity unavailable (${String(err)}) — the /api/v1/iam management surface ALWAYS requires a valid lbap_ API token (fail-closed, even when LBAP_IAM_REQUIRED is off).`,
    );
    parts.push(card);
  }
  try {
    const verdict = await api.auditVerify();
    const card = el("div", "card");
    const badge = el("span", `badge badge-${verdict.ok ? "ok" : "fail"}`);
    text(badge, verdict.ok ? "audit chain verified" : "audit chain BROKEN");
    card.append(badge);
    if (verdict.audit_chain_head) {
      const line = el("p", "state-note empty");
      text(line, `chain head: ${verdict.audit_chain_head}`);
      card.append(line);
    }
    parts.push(card);
  } catch (err) {
    const card = el("div", "card");
    text(card, `Audit chain verify unavailable (${String(err)}) — same fail-closed token gate.`);
    parts.push(card);
  }
  container.replaceChildren(...parts);
}

// ------------------------------------------------- M9-02: teams + workspaces
// The last two M7-08 spec pages. Their GET list surfaces shipped with
// this task (TeamStore::list / WorkspaceStore::list + GET /api/v4/teams
// + GET /api/v4/workspaces); Workflows/Schedules has NO backend surface
// at all, so there is deliberately no such page yet.

export async function renderTeams(container: HTMLElement, api: ControlPlaneApi): Promise<void> {
  setStateMessage(container, "Loading teams…", "loading");
  let items;
  try {
    items = (await api.teams()).items;
  } catch (err) {
    setStateMessage(container, `Teams unavailable: ${String(err)}`, "error");
    return;
  }
  const note = setStateNote(
    "Teams instantiate agents and tasks in dependency waves (execute via POST /api/v4/teams/{id}/execute — the Runs page shows the resulting run).",
  );
  if (items.length === 0) {
    container.replaceChildren(
      setStateNote("No teams yet — create one through POST /api/v4/teams with a validated TeamSpec (agents + dependency-ordered tasks)."),
      note,
    );
    return;
  }
  const table = el("table", "data");
  const head = el("tr");
  for (const h of ["Team", "Id", "Created"]) {
    const th = el("th");
    text(th, h);
    head.append(th);
  }
  table.append(head);
  for (const t of items) {
    const tr = el("tr");
    for (const cell of [t.name, t.id, t.createdAt]) {
      const td = el("td");
      text(td, String(cell));
      tr.append(td);
    }
    table.append(tr);
  }
  container.replaceChildren(table, note);
}

export async function renderWorkspaces(container: HTMLElement, api: ControlPlaneApi): Promise<void> {
  setStateMessage(container, "Loading workspaces…", "loading");
  let items;
  try {
    items = (await api.workspaces()).items;
  } catch (err) {
    setStateMessage(container, `Workspaces unavailable: ${String(err)}`, "error");
    return;
  }
  const parts: HTMLElement[] = [];
  if (items.length === 0) {
    parts.push(setStateNote("No workspaces yet — every run stages one; create a pre-run staging workspace below."));
  } else {
    const table = el("table", "data");
    const head = el("tr");
    for (const h of ["Name", "Archived", "Created", "Updated", "Actions"]) {
      const th = el("th");
      text(th, h);
      head.append(th);
    }
    table.append(head);
    for (const w of items) {
      const tr = el("tr");
      for (const cell of [w.name ?? "(unnamed staging)", w.archived ? "yes" : "no", w.createdAt, w.updatedAt]) {
        const td = el("td");
        text(td, String(cell));
        tr.append(td);
      }
      const actions = el("td");
      if (!w.archived) {
        actions.append(
          rowAction("archive", () =>
            api.archiveWorkspace(w.id).then(() => {
              void renderWorkspaces(container, api);
              return "archived";
            }),
          ),
        );
      } else {
        const done = el("span");
        text(done, "archived");
        actions.append(done);
      }
      tr.append(actions);
      table.append(tr);
    }
    parts.push(table);
  }
  parts.push(
    mutationRow(
      "New staging workspace",
      [{ key: "name", placeholder: "name (blank → unnamed staging)" }],
      "Create",
      async (values) => {
        const created = await api.createWorkspace(values.name || undefined);
        return `workspace ${created.id} created`;
      },
      () => void renderWorkspaces(container, api),
    ),
  );
  container.replaceChildren(...parts);
}

// ------------------------------------------------- workflows & schedules

// M9-05: the M3-07 workflows/schedules surface, rendered. The backend was
// nearly complete (create/versions/repair/execute/resume, executions
// ledger, schedules CRUD + tick); the collection list (M9-05) is the one
// new wire surface. Execution = POST /{id}/execute; executions are listed
// per workflow (the wire requires workflowId). Schedules carry a
// webhook_token on the wire — a capability credential — which is NEVER
// rendered here (metadata-only, the approvals/secrets precedent).

function workflowExecutionsTable(rows: WorkflowExecutionRow[]): HTMLElement {
  const table = el("table", "data");
  const head = el("tr");
  for (const h of ["Execution", "Version", "Status", "Cursor", "Run", "Updated"]) {
    const th = el("th");
    text(th, h);
    head.append(th);
  }
  table.append(head);
  for (const r of rows) {
    const tr = el("tr");
    for (const cell of [r.id, String(r.version), r.status, String(r.cursor), r.run_id, r.updated_at]) {
      const td = el("td");
      text(td, String(cell));
      tr.append(td);
    }
    table.append(tr);
  }
  return table;
}

export async function renderWorkflows(container: HTMLElement, api: ControlPlaneApi): Promise<void> {
  setStateMessage(container, "Loading workflows…", "loading");
  let items: WorkflowRow[];
  let schedules: ScheduleRow[];
  try {
    const [wf, sch] = await Promise.all([api.workflows(), api.schedules()]);
    items = wf.items;
    schedules = sch.schedules;
  } catch (err) {
    setStateMessage(container, `Workflows unavailable: ${String(err)}`, "error");
    return;
  }
  const parts: HTMLElement[] = [];

  const h1 = el("h2", "section-h");
  text(h1, "Workflows");
  parts.push(h1);
  if (items.length === 0) {
    parts.push(setStateNote("No workflows yet — create one via POST /api/v4/workflows (a run can also mint one as provenance)."));
  } else {
    const table = el("table", "data");
    const head = el("tr");
    for (const h of ["Workflow", "Name", "Version", "Created", "Actions"]) {
      const th = el("th");
      text(th, h);
      head.append(th);
    }
    table.append(head);
    for (const w of items) {
      const tr = el("tr");
      for (const cell of [w.id, w.name, String(w.version), w.createdAt]) {
        const td = el("td");
        text(td, String(cell));
        tr.append(td);
      }
      const actions = el("td");
      const execRow = el("tr");
      const execTd = el("td");
      execTd.colSpan = 5;
      actions.append(
        rowAction("execute", async () => {
          // M10-05: the interactive Execute control (the wire contract:
          // POST /{id}/execute; approval-gated steps surface on Approvals).
          await api.executeWorkflow(w.id);
          void renderWorkflows(container, api);
          return `execution started for ${w.name}`;
        }),
      );
      actions.append(
        rowAction("executions", async () => {
          const ledger = await api.executions(w.id);
          execTd.replaceChildren(
            ledger.executions.length === 0
              ? setStateNote("No executions yet — run it via POST /api/v4/workflows/{id}/execute.")
              : workflowExecutionsTable(ledger.executions),
          );
          return `${ledger.executions.length} execution${ledger.executions.length === 1 ? "" : "s"}`;
        }),
      );
      execRow.append(execTd);
      tr.append(actions);
      table.append(tr, execRow);
    }
    const note = setStateNote(
      "Execution is POST /api/v4/workflows/{id}/execute (approval-gated steps render on Approvals & Secrets); the ledger loads per workflow via the executions row action.",
    );
    parts.push(table, note);
  }

  // M10-05: the interactive Create control — a full WorkflowDef rides a
  // single-line JSON input (the API is the power-user surface; this
  // renders the SAME POST /api/v4/workflows the smoke seeds with).
  parts.push(
    mutationRow(
      "New workflow",
      [
        {
          key: "definition",
          placeholder:
            'definition JSON, e.g. {"name":"buy","steps":[{"id":"s1","kind":"navigate","payload":{"url":"https://example.com"}}]}',
        },
      ],
      "Create",
      async (values) => {
        if (!values.definition) throw new Error("definition JSON is required");
        let parsed: unknown;
        try {
          parsed = JSON.parse(values.definition);
        } catch {
          throw new Error("definition is not valid JSON");
        }
        const created = await api.createWorkflow(parsed);
        return `workflow ${created.workflowId} created (v${created.version})`;
      },
      () => void renderWorkflows(container, api),
    ),
  );

  const h2 = el("h2", "section-h");
  text(h2, "Schedules");
  parts.push(h2);
  if (schedules.length === 0) {
    parts.push(setStateNote("No schedules yet — create via POST /api/v4/schedules (spec: cron|interval|webhook, targeting a workflow id + version)."));
  } else {
    const table = el("table", "data");
    const head = el("tr");
    for (const h of ["Schedule", "Kind", "Workflow", "Overlap", "Last fired", "Enabled", "Actions"]) {
      const th = el("th");
      text(th, h);
      head.append(th);
    }
    table.append(head);
    for (const sc of schedules) {
      const tr = el("tr");
      for (const cell of [
        sc.id,
        sc.kind,
        `${sc.workflow_id} @ v${sc.version}`,
        sc.overlap_policy,
        sc.last_fired_at ?? "—",
        sc.enabled ? "yes" : "no",
      ]) {
        const td = el("td");
        text(td, String(cell));
        tr.append(td);
      }
      const actions = el("td");
      actions.append(
        rowAction(sc.enabled ? "disable" : "enable", async () => {
          await api.setScheduleEnabled(sc.id, !sc.enabled);
          void renderWorkflows(container, api);
          return sc.enabled ? "disabled" : "enabled";
        }),
      );
      tr.append(actions);
      table.append(tr);
    }
    const note = setStateNote(
      "The scheduler fires on POST /api/v4/scheduler/tick (a supervisor sidecar or an external cron calls it); webhook schedules fire via POST /api/v4/hooks/{token} — the token itself is a capability and is never displayed.",
    );
    parts.push(table, note);
  }

  container.replaceChildren(...parts);
}

// ------------------------------------------------------- recordings

// M10-05: the #/recordings view — session MP4 recordings with <video>
// playback/download + the REDACTED HAR 1.2 summary (host-only: no URLs,
// headers, or bodies — the approvals/secrets precedent) with the verbatim
// download for the full artifact.
export async function renderRecordings(container: HTMLElement, api: ControlPlaneApi): Promise<void> {
  setStateMessage(container, "Loading recordings…", "loading");
  let items: RecordingRow[];
  try {
    items = (await api.recordings()).items;
  } catch (err) {
    setStateMessage(container, `Recordings unavailable: ${String(err)}`, "error");
    return;
  }
  const parts: HTMLElement[] = [];
  const h = el("h2", "section-h");
  text(h, "Recordings");
  parts.push(h);
  if (items.length === 0) {
    parts.push(
      setStateNote(
        "No recordings yet — enable LBAP_RECORDING=1 at serve setup; finished sessions land here with their MP4 and the HAR collector's output.",
      ),
    );
  } else {
    const table = el("table", "data");
    const head = el("tr");
    for (const th of ["Session", "Recording", "Size", "HAR", "Playback", "Actions"]) {
      const thEl = el("th");
      text(thEl, th);
      head.append(thEl);
    }
    table.append(head);
    for (const r of items) {
      const tr = el("tr");
      for (const cell of [
        r.sessionId,
        r.recording ? `recording.${r.recording.ext}` : "—",
        r.recording ? `${(r.recording.sizeBytes / 1024).toFixed(0)} KiB` : "—",
        r.hasHar ? `network.har (${((r.harSizeBytes ?? 0) / 1024).toFixed(0)} KiB)` : "—",
      ]) {
        const td = el("td");
        text(td, String(cell));
        tr.append(td);
      }
      const playback = el("td");
      if (r.recording) {
        const video = document.createElement("video");
        video.controls = true;
        video.width = 320;
        video.preload = "metadata";
        video.src = api.recordingVideoUrl(r.sessionId);
        playback.append(video);
      } else {
        text(playback, "—");
      }
      tr.append(playback);
      const actions = el("td");
      if (r.hasHar) {
        actions.append(
          rowAction("har summary", async () => {
            const summary: HarSummary = await api.harSummary(r.sessionId);
            return `${summary.entryCount} entries, ${Object.keys(summary.hosts).length} host(s), ${summary.totalResponseBytes} B — ${summary.redaction}`;
          }),
          rowAction("har download", async () => {
            window.open(api.recordingHarUrl(r.sessionId), "_blank");
            return "opened the verbatim HAR 1.2";
          }),
        );
      }
      if (r.recording) {
        actions.append(
          rowAction("video download", async () => {
            window.open(api.recordingVideoUrl(r.sessionId), "_blank");
            return "opened the recording bytes";
          }),
        );
      }
      tr.append(actions);
      table.append(tr);
    }
    parts.push(table);
  }
  container.replaceChildren(...parts);
}
