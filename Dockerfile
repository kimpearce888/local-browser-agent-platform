# M4-05 (ADR-045 §4): multi-stage image for the LBAP self-host stack.
# M10-06: stage 1a builds the Rust binaries (release); stage 1b builds
# the web control plane UI (ui/dist); stage 2 carries the binaries, the
# built UI, the Python host worker (uv-managed deps from uv.lock) and
# the REAL browser runtime (Chromium + FFmpeg for the ADR-059 recorder)
# — the api-server spawns workers per-run (M7-01), so ONE image runs
# everything; LBAP_BIND (default 127.0.0.1:8674) is what compose sets.

FROM rust:1-bookworm AS rust-build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# Vendored deps first so source edits don't invalidate the lock layer.
RUN cargo build --release --bin lbap-api-server --bin lbap --bin mcp-cli

FROM node:22-bookworm-slim AS ui-build
WORKDIR /ui
COPY ui/package.json ui/pnpm-lock.yaml* ./
RUN corepack enable && (pnpm install --frozen-lockfile || pnpm install)
COPY ui/ ./
RUN pnpm build

FROM python:3.12-slim-bookworm AS runtime
COPY --from=ghcr.io/astral-sh/uv:latest /uv /usr/local/bin/uv
# M10-06: the REAL browser runtime — Chromium (CfT-grade distro build)
# + FFmpeg (the MP4 recorder) + a CJK-capable font stack. Nothing here
# phones home at build time beyond the Debian archive mirrors.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
       chromium ffmpeg fonts-noto-cjk fonts-liberation ca-certificates wget \
    && rm -rf /var/lib/apt/lists/*
ENV LBAP_CHROMIUM_PATH=/usr/bin/chromium
WORKDIR /opt/lbap
COPY --from=rust-build /src/target/release/lbap-api-server /usr/local/bin/lbap-api-server
COPY --from=rust-build /src/target/release/lbap /usr/local/bin/lbap
COPY --from=rust-build /src/target/release/mcp-cli /usr/local/bin/mcp-cli
# M10-06: the built UI is SERVED (M7-08 ADR-063 static serving).
COPY --from=ui-build /ui/dist /opt/lbap/ui/dist
ENV LBAP_UI_DIST=/opt/lbap/ui/dist
COPY python/pyproject.toml python/uv.lock ./host_worker/
COPY python/host_worker ./host_worker/host_worker
RUN cd host_worker && uv sync --frozen --no-dev
ENV LBAP_HOST_WORKER_BIN=/opt/lbap/host_worker/.venv/bin/python
ENV LBAP_WORKER_DIR=/opt/lbap/host_worker
EXPOSE 8674
# api-server is the long-running service (it spawns per-run workers).
ENTRYPOINT ["/usr/local/bin/lbap-api-server"]
