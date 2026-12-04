---
name: chromium-cdp-multiplexer-and-viewer
description: Implement the Rust-owned Chromium supervisor, authenticated CDP gateway, single Page.startScreencast multiplexer, interactive viewer, wall-clock-paced MP4 recorder, and HAR capture.
---

# Skill: Chromium Supervisor, CDP Multiplexer & Live Viewer

1. **Process Tree Guarantee:** Spawn Chromium in dedicated process group/cgroup (or Job Object); kill full tree and verify exit before releasing profile lease.
2. **Browser Flags:** Support `allowResizing`, `pdfRendererEnabled`, proxy flags, Manifest V3 `--load-extension`, and fingerprint profiles.
3. **Single CDP Multiplexer:** Owns `Page.startScreencast` (bounded in-flight acks) and fans out to WebSocket Live Viewer, Wall-Clock-Paced MP4 Recorder (PTS frame duplication at target FPS -> FFmpeg/GStreamer H.264 MP4), Redacted HAR 1.2 Collector, and scoped secondary observers.
4. **Viewer Correctness:** Enforce exclusive input lease (`agent|human|readonly`), lock viewport during agent runs, bridge clipboard & IME via `Input.insertText`, and offer one-click "Open Native Chromium Window" fallback.
5. **Profile Cache Stripping:** Always exclude `Cache/`, `Code Cache/`, `GPUCache/`, `GrShaderCache/`, `ShaderCache/`, `GraphiteDawnCache/`, `Service Worker/CacheStorage/`, and `Crashpad/` from profile snapshots.
