# M4-05 (ADR-045 §4): multi-stage image for the LBAP self-host stack.
# Stage 1 compiles the Rust binaries (release); stage 2 carries the
# binaries plus the Python host worker (uv-managed deps from uv.lock).
# The live image build runs on the release host — this sandbox has no
# docker daemon; packaging tests validate the FILE structure.

FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# Vendored deps first so source edits don't invalidate the lock layer.
RUN cargo build --release --bin lbap-api-server --bin lbap --bin mcp-cli

FROM python:3.12-slim-bookworm AS runtime
COPY --from=ghcr.io/astral-sh/uv:latest /uv /usr/local/bin/uv
WORKDIR /opt/lbap
COPY --from=build /src/target/release/lbap-api-server /usr/local/bin/lbap-api-server
COPY --from=build /src/target/release/lbap /usr/local/bin/lbap
COPY --from=build /src/target/release/mcp-cli /usr/local/bin/mcp-cli
COPY python/pyproject.toml python/uv.lock ./host_worker/
COPY python/host_worker ./host_worker/host_worker
RUN cd host_worker && uv sync --frozen --no-dev
ENV LBAP_HOST_WORKER_BIN=/opt/lbap/host_worker/.venv/bin/python
EXPOSE 8080
# api-server is the long-running service; host-worker shares the image
# with a different entrypoint (see packaging/compose.yaml).
ENTRYPOINT ["/usr/local/bin/lbap-api-server"]
