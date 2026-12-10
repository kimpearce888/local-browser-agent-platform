/**
 * Pure control-plane view logic (M1-10, ADR-020): hash routing, the
 * Setup Wizard state machine, and the Overview aggregate. No DOM, no
 * fetch — everything here is unit-tested against typed responses.
 */
import type { Check, Diagnostics, ModelProvider, ProfileRow, RunRow, SessionRow } from "../controlPlane";
export type { Diagnostics };

// ------------------------------------------------------------------ router

export const VIEWS = [
  "overview",
  "wizard",
  "agents",
  "runs",
  "sessions",
  "browsers",
  "profiles",
  "models",
  "diagnostics",
  "proxies",
  "extensions",
  "integrations",
  "approvals",
  "audit",
  "teams",
  "workspaces",
  "workflows",
  "recordings",
] as const;

export type ViewId = (typeof VIEWS)[number];

/** Parse a location hash into a view id (unknown → overview). */
export function viewFromHash(hash: string): ViewId {
  const raw = hash.replace(/^#\/?/, "");
  return (VIEWS as readonly string[]).includes(raw) ? (raw as ViewId) : "overview";
}

// ------------------------------------------------- webhook ledger summary

export interface DeliveryStatusLike {
  status: string;
}

export interface DeliverySummary {
  delivered: number;
  failed: number;
  pending: number;
  total: number;
}

/**
 * M9-01: classify webhook-delivery ledger rows into the three REAL
 * statuses the pump writes ("pending" = queued or awaiting retry,
 * "delivered", "failed"). Unknown statuses are honest "pending" so a
 * future server-side status never silently vanishes from the counts.
 */
export function summarizeDeliveries(rows: DeliveryStatusLike[]): DeliverySummary {
  const summary: DeliverySummary = { delivered: 0, failed: 0, pending: 0, total: rows.length };
  for (const row of rows) {
    if (row.status === "delivered") summary.delivered += 1;
    else if (row.status === "failed") summary.failed += 1;
    else summary.pending += 1;
  }
  return summary;
}


// ------------------------------------------------------------------ wizard

export interface WizardStep {
  check: Check;
  index: number;
  /** A blocked step stops progression until resolved. */
  blocked: boolean;
}

export interface WizardState {
  steps: WizardStep[];
  cursor: number;
  completed: boolean;
}

/**
 * Fold diagnostics checks into sequential wizard steps. Required checks
 * must be `ok` to pass; non-required warns pass with a note. The cursor
 * parks at the first failing required step; completion only when every
 * required step passed.
 */
export function wizardFromDiagnostics(diag: Diagnostics): WizardState {
  const steps: WizardStep[] = diag.checks.map((check, index) => ({
    check,
    index,
    blocked: check.required && check.status !== "ok",
  }));
  let cursor = steps.findIndex((s) => s.blocked);
  if (cursor === -1) cursor = steps.length;
  return {
    steps,
    cursor,
    completed: steps.every((s) => !s.blocked),
  };
}

/** Advance past an (optional/warn) step — required blockers cannot be skipped. */
export function advanceWizard(state: WizardState, stepIndex: number): WizardState {
  if (stepIndex >= state.steps.length || state.steps[stepIndex].blocked) return state;
  const cursor = Math.max(state.cursor, stepIndex + 1);
  return { ...state, cursor, completed: state.completed || cursor >= state.steps.length && state.steps.every((s) => !s.blocked) };
}

// ---------------------------------------------------------------- overview

export interface Overview {
  profiles: number;
  runs: number;
  runsDone: number;
  runsSuccessful: number | null;
  sessions: number;
  modelsReachable: number;
  modelsTotal: number;
  ready: boolean | null;
  /** Human roll-up used by the Overview cards. */
  headline: string;
}

export function aggregateOverview(input: {
  diagnostics: Diagnostics | null;
  profiles: ProfileRow[];
  runs: RunRow[];
  sessions: SessionRow[];
  providers: ModelProvider[];
}): Overview {
  const runsDone = input.runs.filter((r) => r.is_done).length;
  const judged = input.runs.filter((r) => r.is_successful !== null);
  const runsSuccessful = judged.length === 0 ? null : judged.filter((r) => r.is_successful).length;
  const modelsReachable = input.providers.filter((p) => p.reachable).length;
  const ready = input.diagnostics?.ready ?? null;
  const parts = [
    `${input.profiles.length} profile${input.profiles.length === 1 ? "" : "s"}`,
    `${input.runs.length} run${input.runs.length === 1 ? "" : "s"}`,
    `${modelsReachable}/${input.providers.length} model providers reachable`,
  ];
  if (ready !== null) parts.push(ready ? "setup complete" : "setup incomplete");
  return {
    profiles: input.profiles.length,
    runs: input.runs.length,
    runsDone,
    runsSuccessful,
    sessions: input.sessions.length,
    modelsReachable,
    modelsTotal: input.providers.length,
    ready,
    headline: parts.join(" · "),
  };
}

// ------------------------------------------------------- M9-04: judgement

/**
 * The `judgement` column holds the judge's verdict VERBATIM (PSD §4) — the
 * python judge writes {is_successful, is_done, reasons, …}; other producers
 * may write their own shape. Render shape-agnostically, never invent.
 */
export function formatJudgement(judgement: unknown): string {
  if (judgement === null || judgement === undefined) return "—";
  if (typeof judgement === "string") {
    // A bare string is shown truncated, not parsed — honest about shape.
    return judgement.length > 48 ? `${judgement.slice(0, 45)}…` : judgement;
  }
  if (typeof judgement === "object") {
    const j = judgement as Record<string, unknown>;
    // The python judge's documented third state: null = "uncertain"
    // (judge failure is never counted as task success/failure).
    if (typeof j.is_successful === "boolean" || j.is_successful === null) {
      const verdict =
        j.is_successful === null ? "uncertain" : j.is_successful ? "success" : "fail";
      const reasons = Array.isArray(j.reasons) ? j.reasons.length : 0;
      return reasons > 0 ? `${verdict} (${reasons} reason${reasons === 1 ? "" : "s"})` : verdict;
    }
    if (typeof j.verdict === "string") return j.verdict;
    const raw = JSON.stringify(judgement);
    return raw.length > 48 ? `${raw.slice(0, 45)}…` : raw;
  }
  return String(judgement);
}
