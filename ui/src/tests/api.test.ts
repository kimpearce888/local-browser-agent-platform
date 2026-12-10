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
