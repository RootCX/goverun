FROM rust:1-bookworm@sha256:77fac8b98f9f46062bb680b6d25d5bcaabfc400143952ebc572e924bcbedc3fa AS builder

WORKDIR /src

COPY Cargo.toml Cargo.lock ./
COPY core ./core
COPY crates ./crates
COPY runtime/client ./runtime/client

RUN --mount=type=cache,id=rootcx-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=rootcx-release-target,target=/src/target,sharing=locked \
    find core crates runtime/client -type f -exec touch {} + \
    && cargo build --locked --release --package rootcx-core \
    && cp target/release/rootcx-core /rootcx-core \
    && cargo build --locked --release --package goverun-local \
    && cp target/release/goverun-local /goverun-local

FROM oven/bun:1.3.10@sha256:b86c67b531d87b4db11470d9b2bd0c519b1976eee6fcd71634e73abfa6230d2e AS bun

FROM debian:bookworm-slim@sha256:7b140f374b289a7c2befc338f42ebe6441b7ea838a042bbd5acbfca6ec875818

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl git \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /rootcx-core /usr/local/bin/rootcx-core
COPY --from=builder /goverun-local /usr/local/bin/goverun-local
COPY --from=bun /usr/local/bin/bun /opt/rootcx/resources/bun
COPY core/resources/integrations /opt/rootcx/resources/integrations
COPY docker/core-entrypoint.sh /usr/local/bin/core-entrypoint

RUN chmod 0755 /usr/local/bin/rootcx-core /usr/local/bin/goverun-local /usr/local/bin/core-entrypoint /opt/rootcx/resources/bun \
    && mkdir -p /data \
    && chgrp -R 0 /data \
    && chmod -R g=u /data

ENV BUN_PATH=/opt/rootcx/resources/bun \
    ROOTCX_RESOURCES=/opt/rootcx/resources \
    HOME=/data \
    XDG_DATA_HOME=/data

LABEL org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.vendor="RootCX SRL"
COPY LICENSE.md NOTICE /usr/share/doc/goverun/

USER 1000
EXPOSE 9100

ENTRYPOINT ["/usr/local/bin/core-entrypoint"]
CMD ["rootcx-core", "--daemon"]
