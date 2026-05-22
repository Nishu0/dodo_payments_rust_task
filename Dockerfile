# shared multi stage build for both binaries in the workspace.
# pass the cargo package name via BIN_NAME: `mock-psp` or `invoice-service`.

ARG BIN_NAME

# --- builder --------------------------------------------------------------
FROM rust:1.90-slim-bookworm AS builder
ARG BIN_NAME
WORKDIR /app

RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

ENV CARGO_TERM_COLOR=never
RUN cargo build --release --locked -p "${BIN_NAME}"
RUN cp "/app/target/release/${BIN_NAME}" /app/app

# --- runtime --------------------------------------------------------------
FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --create-home --shell /usr/sbin/nologin dodo

COPY --from=builder --chown=dodo:dodo /app/app /usr/local/bin/app
USER dodo
ENTRYPOINT ["/usr/local/bin/app"]
