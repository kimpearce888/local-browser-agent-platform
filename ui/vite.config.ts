import { defineConfig } from "vitest/config";

export default defineConfig({
  // The Web Control Plane is served by the Rust api-server on 127.0.0.1;
  // dev proxy forwards API calls so the UI runs against the real backend.
  server: {
    port: 5173,
    strictPort: true,
    proxy: {
      "/api": "http://127.0.0.1:8674",
      "/healthz": "http://127.0.0.1:8674",
    },
  },
  test: {
    environment: "node",
    include: ["src/**/*.test.ts"],
  },
});
