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
] as const;

export type ViewId = (typeof VIEWS)[number];

/** Parse a location hash into a view id (unknown → overview). */
export function viewFromHash(hash: string): ViewId {
  const raw = hash.replace(/^#\/?/, "");
  return (VIEWS as readonly string[]).includes(raw) ? (raw as ViewId) : "overview";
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
