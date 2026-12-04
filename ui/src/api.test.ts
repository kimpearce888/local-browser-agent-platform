import { describe, expect, it } from "vitest";
import { renderStatus } from "./api";

const meta = {
  name: "local-browser-agent-platform",
  version: "0.1.0",
  spec: "5.0",
  milestone: "M0",
  cloud_fallback: false,
};

describe("renderStatus", () => {
  it("renders name, version, spec, milestone and health", () => {
    const text = renderStatus(meta, { status: "ok" });
    expect(text).toContain("local-browser-agent-platform v0.1.0");
    expect(text).toContain("spec 5.0 · milestone M0");
    expect(text).toContain("cloud fallback: disabled");
    expect(text).toContain("healthz: ok");
  });

  it("flags a cloud fallback violation loudly", () => {
    const text = renderStatus({ ...meta, cloud_fallback: true }, { status: "ok" });
    expect(text).toContain("ENABLED (violation)");
  });
});
