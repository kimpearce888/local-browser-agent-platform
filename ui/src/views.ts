/**
 * View renderers for the Local Web Control Plane (M1-10, ADR-020).
 * Each view fetches its own read-model endpoint and renders explicit
 * loading / error / empty / data states. Mutation affordances render
 * disabled with an "M1-11" label — the platform is read-only from the
 * UI until the M1-11 acceptance flow lands.
 */
import type { ControlPlaneApi } from "./controlPlane";
import type { Check } from "./controlPlane";
import { aggregateOverview, type ViewId, type WizardState, wizardFromDiagnostics } from "./lib/control";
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
  for (const h of ["Session", "Profile", "Snapshot version", "Used at"]) {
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
    table.append(tr);
  }
  container.replaceChildren(table);
}

// -------------------------------------------------------------------- runs

export async function renderRuns(container: HTMLElement, api: ControlPlaneApi, viewerTarget: HTMLElement): Promise<void> {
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
    for (const h of ["Run", "Status", "Done", "Successful", "Updated"]) {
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
        r.updated_at,
      ]) {
        const td = el("td");
        text(td, String(cell));
        tr.append(td);
      }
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
      () => void renderRuns(container, api, viewerTarget),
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
  native.addEventListener("click", () => {
    window.open("/api/v1/viewer/local/live", "_blank", "width=1280,height=800");
  });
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
  return { client, target, connect: () => client.connect(), disconnect: () => client.close() };
}

export function renderView(
  view: ViewId,
  views: Record<ViewId, HTMLElement>,
): void {
  for (const [id, node] of Object.entries(views)) {
    (node as HTMLElement).hidden = id !== view;
  }
}
