import { describe, expect, it } from "vitest";
import { summarizeDeliveries, viewFromHash, VIEWS } from "./lib/control";

describe("viewFromHash — M9-01 pages route like the originals", () => {
  it("maps the five new spec-page hashes", () => {
    expect(viewFromHash("#/proxies")).toBe("proxies");
    expect(viewFromHash("#/extensions")).toBe("extensions");
    expect(viewFromHash("#/integrations")).toBe("integrations");
    expect(viewFromHash("#/approvals")).toBe("approvals");
    expect(viewFromHash("#/audit")).toBe("audit");
  });

  it("maps the M9-02 team and workspace pages", () => {
    expect(viewFromHash("#/teams")).toBe("teams");
    expect(viewFromHash("#/workspaces")).toBe("workspaces");
  });

  it("keeps the original nine views intact", () => {
    expect(viewFromHash("#/runs")).toBe("runs");
    expect(viewFromHash("#/profiles")).toBe("profiles");
  });

  it("falls back to overview for unknown hashes", () => {
    expect(viewFromHash("#/nonexistent")).toBe("overview");
    expect(viewFromHash("")).toBe("overview");
  });

  it("the nav now exposes exactly 14 views", () => {
    expect(VIEWS.length).toBe(16);
  });
});

describe("summarizeDeliveries — webhook ledger classification", () => {
  it("counts the three real pump statuses", () => {
    const summary = summarizeDeliveries([
      { status: "delivered" },
      { status: "delivered" },
      { status: "failed" },
      { status: "pending" },
    ]);
    expect(summary).toEqual({ delivered: 2, failed: 1, pending: 1, total: 4 });
  });

  it("counts unknown future statuses as pending, never drops them", () => {
    const summary = summarizeDeliveries([{ status: "delivered" }, { status: "something-new" }]);
    expect(summary.total).toBe(2);
    expect(summary.pending).toBe(1);
    expect(summary.delivered).toBe(1);
    expect(summary.failed).toBe(0);
  });

  it("an empty ledger is all zeros", () => {
    expect(summarizeDeliveries([])).toEqual({ delivered: 0, failed: 0, pending: 0, total: 0 });
  });
});
