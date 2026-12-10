import { describe, expect, it, vi } from "vitest";
import { formatJudgement, summarizeDeliveries, viewFromHash, VIEWS } from "./lib/control";
import { ControlPlaneApi } from "./controlPlane";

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

  it("maps the M9-05 workflows page", () => {
    expect(viewFromHash("#/workflows")).toBe("workflows");
  });

  it("the nav now exposes exactly 18 views", () => {
    expect(VIEWS.length).toBe(18);
  });

  it("maps the M10-05 recordings page", () => {
    expect(viewFromHash("#/recordings")).toBe("recordings");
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

describe("controlPlane share contract — M9-03 (M2-07 capability seam)", () => {
  it("maps the JSON null wire answer to the honest never-shared contract, then POSTs to enable", async () => {
    const calls: Array<{ method: string; url: string }> = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string, init?: { method?: string; body?: string }) => {
        calls.push({ method: init?.method ?? "GET", url });
        if (calls.length === 1) return { ok: true, status: 200, json: async () => null };
        return {
          ok: true,
          status: 200,
          json: async () => ({
            id: "sh1",
            shareToken: "tok",
            sessionId: "sess-1",
            isActive: true,
            viewCount: 0,
            createdAt: "2026-12-09",
            shareUrl: "http://127.0.0.1:8917/api/v4/share/tok",
          }),
        };
      }),
    );
    try {
      const api = new ControlPlaneApi("");
      expect(await api.sessionShare("sess-1")).toBeNull();
      const enabled = await api.enableShare("sess-1");
      expect(enabled.shareUrl).toContain("/api/v4/share/tok");
      expect(calls[0]).toEqual({ method: "GET", url: "/api/v4/sessions/sess-1/share" });
      expect(calls[1]).toEqual({ method: "POST", url: "/api/v4/sessions/sess-1/share" });
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("revokeShare PUTs the isActive wire key (not active)", async () => {
    const bodies: Array<{ method: string; url: string; body?: string }> = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string, init?: { method?: string; body?: string }) => {
        bodies.push({ method: init?.method ?? "GET", url, body: init?.body });
        return { ok: true, status: 200, json: async () => ({ isActive: false }) };
      }),
    );
    try {
      const api = new ControlPlaneApi("");
      await api.revokeShare("sess-2");
      expect(bodies[0].method).toBe("PUT");
      expect(bodies[0].url).toBe("/api/v4/sessions/sess-2/share");
      expect(bodies[0].body).toBe('{"isActive":false}');
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe("formatJudgement — M9-04 judge verdict, shape-agnostic", () => {
  it("renders the dash of honesty when the judge never ran", () => {
    expect(formatJudgement(null)).toBe("—");
    expect(formatJudgement(undefined)).toBe("—");
  });

  it("maps the python judge shape (is_successful + reasons)", () => {
    expect(formatJudgement({ is_successful: true })).toBe("success");
    expect(formatJudgement({ is_successful: false, reasons: ["a", "b"] })).toBe("fail (2 reasons)");
    expect(formatJudgement({ is_successful: true, reasons: ["one"] })).toBe("success (1 reason)");
    expect(formatJudgement({ is_successful: null, reasons: ["broken judge"] })).toBe(
      "uncertain (1 reason)",
    );
    expect(formatJudgement({ is_successful: false })).toBe("fail");
  });

  it("passes through other producers' verdict strings verbatim", () => {
    expect(formatJudgement({ verdict: "pass", model: "qwen3-local" })).toBe("pass");
  });

  it("never invents: unknown shapes render truncated verbatim", () => {
    expect(formatJudgement("plain text")).toBe("plain text");
    expect(formatJudgement("x".repeat(80))).toBe(`${"x".repeat(45)}…`);
    expect(formatJudgement({ answer: 42 })).toBe('{"answer":42}');
    expect(formatJudgement(7)).toBe("7");
  });
});
