# syntax=docker/dockerfile:1.7
# djaySync server image. Built for linux/amd64 and linux/arm64 by
# .github/workflows/server-image.yml and published to GHCR.
# The builder always runs on the build machine's architecture and
# cross-compiles for the target, so arm64 builds do not need emulation.

ARG RUST_IMAGE=rust:1.99.1-bookworm
ARG RUNTIME_IMAGE=gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f

FROM --platform=$BUILDPLATFORM ${RUST_IMAGE} AS build
ARG TARGETARCH
WORKDIR /src
RUN set -eux; \
    case "$TARGETARCH" in \
      amd64) echo x86_64-unknown-linux-gnu > /target; CROSS=x86-64-linux-gnu ;; \
      arm64) echo aarch64-unknown-linux-gnu > /target; CROSS=aarch64-linux-gnu ;; \
      *) echo "unsupported arch $TARGETARCH"; exit 1 ;; \
    esac; \
    if [ "$(dpkg --print-architecture)" != "$TARGETARCH" ]; then \
      apt-get update; \
      apt-get install -y --no-install-recommends gcc-${CROSS} libc6-dev-${TARGETARCH}-cross; \
      rm -rf /var/lib/apt/lists/*; \
      command -v ${CROSS}-gcc; \
      echo "${CROSS}-gcc" > /cc; \
    else echo gcc > /cc; fi; \
    rustup target add "$(cat /target)"
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    set -eux; T="$(cat /target)"; CC_BIN="$(cat /cc)"; \
    export CC_$(echo "$T" | tr - _)="$CC_BIN"; \
    export CARGO_TARGET_$(echo "$T" | tr a-z- A-Z_)_LINKER="$CC_BIN"; \
    cargo build --locked --release -p djaysync-server --target "$T"; \
    install -D -m 0755 "target/$T/release/djaysync-server" /out/djaysync-server; \
    mkdir -p /out/data/db /out/data/media /out/data/transit /out/data/backups

FROM ${RUNTIME_IMAGE}
LABEL org.opencontainers.image.title="djaySync server" \
      org.opencontainers.image.description="Self-hosted rendezvous, sequencing and media relay for djaySync" \
      org.opencontainers.image.source="https://github.com/palermostest25/djaySync" \
      org.opencontainers.image.licenses="MIT"
COPY --from=build /out/djaysync-server /usr/local/bin/djaysync-server
# Empty mount points owned by the default non-root user (65532).
COPY --from=build --chown=65532:65532 /out/data /data
ENV DJAYSYNC_LISTEN=0.0.0.0:8080 \
    DJAYSYNC_DB_PATH=/data/db/server.sqlite3 \
    DJAYSYNC_MEDIA_DIR=/data/media \
    DJAYSYNC_TRANSIT_DIR=/data/transit \
    DJAYSYNC_BACKUP_DIR=/data/backups
USER 65532:65532
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 CMD ["/usr/local/bin/djaysync-server", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/djaysync-server"]
CMD ["serve"]
