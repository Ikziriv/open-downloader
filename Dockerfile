# Multi-stage minimal Docker image for Open Downloader headless daemon
# (REST API v1 + Live SSE + MCP Server + Embedded Web Control Center).

FROM rust:1.86-slim-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/od-core crates/od-core
COPY crates/od-api crates/od-api
COPY crates/od-cli crates/od-cli
COPY crates/od-nmh crates/od-nmh
# Stub out od-app member so workspace manifest resolves without pulling GPUI deps
RUN mkdir -p crates/od-app/src \
    && printf '[package]\nname = "od-app"\nversion = "0.2.0"\nedition = "2024"\n' > crates/od-app/Cargo.toml \
    && printf 'fn main() {}\n' > crates/od-app/src/main.rs
RUN cargo build --release -p od-cli

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/target/release/od /usr/local/bin/od
RUN mkdir -p /downloads /data
ENV XDG_DATA_HOME=/data
EXPOSE 19799
VOLUME ["/downloads", "/data"]
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s \
    CMD curl -sf http://127.0.0.1:19799/api/v1/health || exit 1
ENTRYPOINT ["od", "serve", "--addr", "0.0.0.0:19799", "--dir", "/downloads"]
