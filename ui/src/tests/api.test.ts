import { describe, expect, it } from "vitest";
import { api, testCalls } from "./setup-helpers";

describe("api client", () => {
  it("creates runs with providerId + model (M11-02 hook 2)", async () => {
    await api.createRun({ task: "open", sessionId: "s1", providerId: "lm-studio", model: "m" });
    const calls = testCalls();
    const last = calls.at(-1)!;
    expect(last.path).toBe("/api/v4/runs");
    const body = JSON.parse(String(last.init?.body));
    expect(body.providerId).toBe("lm-studio");
    expect(body.model).toBe("m");
    expect(body.sessionId).toBe("s1");
  });

  it("builds download + archive urls (M11-02 hook 1)", () => {
    expect(api.fileDownloadUrl("ws", "outputs/a.html")).toBe(
      "/api/v4/workspaces/ws/files/download?path=outputs%2Fa.html",
    );
    expect(api.archiveUrl("ws")).toBe("/api/v4/workspaces/ws/archive.zip");
    expect(api.fileByIdDownloadUrl("ws", "fid")).toBe("/api/v4/workspaces/ws/files/fid/download");
  });

  it("exposes viewer + recording endpoints", () => {
    expect(api.viewerStreamUrl("s")).toContain("/api/v1/viewer/s/stream");
    expect(api.recordingVideoUrl("s")).toBe("/api/v4/recordings/s/video");
  });
});

describe("M13 fixes", () => {
  it("D1: cancelRun POSTs the registered /cancel route (the old PATCH 405'd)", async () => {
    await api.cancelRun("run-1");
    const last = testCalls().at(-1)!;
    expect(last.path).toBe("/api/v4/runs/run-1/cancel");
    expect(last.init?.method).toBe("POST");
  });

  it("D8: seedApiKey stores the local key when none is set", async () => {
    localStorage.removeItem("lbap.apiKey");
    await api.seedApiKey();
    // The stub answers {} (no key field) — must NOT store garbage.
    expect(localStorage.getItem("lbap.apiKey")).toBe(null);
    localStorage.setItem("lbap.apiKey", "buse_existing");
    await api.seedApiKey();
    expect(localStorage.getItem("lbap.apiKey")).toBe("buse_existing");
    localStorage.removeItem("lbap.apiKey");
  });

  it("D10: createRun carries the composer's per-run toggles", async () => {
    await api.createRun({ task: "t", useVision: true, independentJudge: false });
    const body = JSON.parse(String(testCalls().at(-1)!.init?.body));
    expect(body.useVision).toBe(true);
    expect(body.independentJudge).toBe(false);
  });
});
