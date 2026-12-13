# syntax=docker/dockerfile:1

# ---- build ----
FROM rust:1-bookworm AS builder
# cmake builds the vendored libopus statically (no libopus needed at runtime). The bundled
# SQLite (rusqlite "bundled") is compiled with the image's gcc, also nothing needed at runtime.
RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake pkg-config \
    && rm -rf /var/lib/apt/lists/*
ENV LIBOPUS_NO_PKG=1 \
    LIBOPUS_STATIC=1
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
# Patched songbird ([patch.crates-io], see vendor/SONGBIRD_PATCH.md).
COPY vendor ./vendor
COPY src ./src
COPY docs ./docs
COPY stations.txt ./
COPY assets ./assets
# Registry and target dir live in BuildKit cache mounts, so dependency builds are reused.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked \
    && cp target/release/davinci-fm /usr/local/bin/davinci-fm

# ---- runtime ----
FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --no-create-home --uid 10001 --shell /usr/sbin/nologin davinci \
    && mkdir -p /data \
    && chown 10001:10001 /data
COPY --from=builder /usr/local/bin/davinci-fm /usr/local/bin/davinci-fm
# Sound effects for /efect (effects.txt + Ogg Opus clips), read once at startup. Read-only
# for the bot; to add one, add the file and its line and rebuild.
COPY effects /usr/local/share/davinci-fm/effects
# Fewer glibc malloc arenas keeps RSS low with many threads.
# STATE_FILE: sessions to resume after a restart and per-server settings, on the /data
# volume (created above, owned by the bot's user so a fresh named volume is writable).
ENV MALLOC_ARENA_MAX=2 \
    HTTP_BIND=0.0.0.0:8080 \
    STATE_FILE=/data/state.json \
    EFFECTS_DIR=/usr/local/share/davinci-fm/effects \
    RUST_LOG=info
USER davinci
VOLUME /data
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=60s --retries=3 \
    CMD ["/usr/local/bin/davinci-fm", "--healthcheck"]
ENTRYPOINT ["/usr/local/bin/davinci-fm"]
