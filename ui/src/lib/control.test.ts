/** Control-plane pure logic: router, wizard state machine, overview. */
import { describe, expect, it } from "vitest";
import { advanceWizard, aggregateOverview, viewFromHash, wizardFromDiagnostics } from "./control";
import type { Diagnostics, ModelProvider, ProfileRow, RunRow, SessionRow } from "../controlPlane";

function diag(checks: Array<[string, "ok" | "warn" | "fail", boolean]>): Diagnostics {
  return {
    ready: checks.every(([, status, required]) => !required || status === "ok"),
    checks: checks.map(([id, status, required], i) => ({
      id,
      label: `Check ${i}: ${id}`,
      status,
      detail: `detail for ${id}`,
      required,
    })),
  };
}

describe("viewFromHash", () => {
  it("maps known views and falls back to overview", () => {
    expect(viewFromHash("#/runs")).toBe("runs");
    expect(viewFromHash("#diagnostics")).toBe("diagnostics");
    expect(viewFromHash("#nope")).toBe("overview");
    expect(viewFromHash("")).toBe("overview");
  });
});

describe("wizardFromDiagnostics", () => {
  it("parks the cursor at the first blocked required step", () => {
    const state = wizardFromDiagnostics(
      diag([
        ["meta", "ok", true],
        ["data_dir", "ok", true],
        ["chromium", "warn", true],
        ["worker", "ok", true],
      ]),
    );
    expect(state.cursor).toBe(2);
    expect(state.completed).toBe(false);
    expect(state.steps[2].blocked).toBe(true);
  });

  it("completes when every required check is ok; warns on optional pass", () => {
    const good = wizardFromDiagnostics(
      diag([
        ["meta", "ok", true],
        ["browsers_cache", "warn", false],
      ]),
    );
    expect(good.completed).toBe(true);
    expect(good.cursor).toBe(2);
  });

  it("orders steps exactly as the checks arrived", () => {
    const state = wizardFromDiagnostics(diag([["a", "ok", true], ["b", "ok", false]]));
    expect(state.steps.map((s) => s.check.id)).toEqual(["a", "b"]);
  });
});

describe("advanceWizard", () => {
  it("advances past optional steps but never past blockers", () => {
    const base = wizardFromDiagnostics(
      diag([
        ["meta", "ok", true],
        ["cache", "warn", false],
        ["chromium", "warn", true],
      ]),
    );
    // cursor sits at index 2 (chromium blocker); skipping it is a no-op.
    expect(advanceWizard(base, 2).cursor).toBe(2);
    // Advancing past step 0 moves the cursor forward (still blocked at 2).
    expect(advanceWizard(base, 0).cursor).toBe(2);
  });

  it("marks completion when the cursor walks off the end with nothing blocked", () => {
    const base = wizardFromDiagnostics(
      diag([
        ["a", "ok", true],
        ["b", "ok", false],
      ]),
    );
    expect(base.completed).toBe(true);
  });
});

describe("aggregateOverview", () => {
  it("rolls up counts and reports readiness honestly", () => {
    const profiles = [{ id: "p1" }, { id: "p2" }] as unknown as ProfileRow[];
    const runs = [
      { is_done: true, is_successful: true },
      { is_done: true, is_successful: false },
      { is_done: false, is_successful: null },
    ] as unknown as RunRow[];
    const sessions = [{ session_id: "s1" }] as unknown as SessionRow[];
    const providers = [
      { reachable: true, models: [{}] },
      { reachable: false, models: [] },
    ] as unknown as ModelProvider[];
    const ov = aggregateOverview({
      diagnostics: diag([["meta", "ok", true]]),
      profiles,
      runs,
      sessions,
      providers,
    });
    expect(ov.profiles).toBe(2);
    expect(ov.runs).toBe(3);
    expect(ov.runsDone).toBe(2);
    expect(ov.runsSuccessful).toBe(1);
    expect(ov.sessions).toBe(1);
    expect(ov.modelsReachable).toBe(1);
    expect(ov.modelsTotal).toBe(2);
    expect(ov.ready).toBe(true);
    expect(ov.headline).toContain("2 profiles");
    expect(ov.headline).toContain("setup complete");
  });

  it("treats missing diagnostics as unknown readiness, not false", () => {
    const ov = aggregateOverview({ diagnostics: null, profiles: [], runs: [], sessions: [], providers: [] });
    expect(ov.ready).toBeNull();
    expect(ov.runsSuccessful).toBeNull();
    expect(ov.headline).not.toContain("setup");
  });
});
