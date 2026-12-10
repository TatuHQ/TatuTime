# syntax=docker/dockerfile:1.29

# ---------------------------------------------------------------------------
# Builder: the exact toolchain rust-toolchain.toml pins, so the image is built
# by the same compiler CI and developers use. Pinned by tag *and* digest: the
# digest is what makes the build reproducible, the tag keeps it readable.
# ---------------------------------------------------------------------------
FROM rust:1.100.1-slim-trixie@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578 AS builder

WORKDIR /build
ENV CARGO_TERM_COLOR=never \
  CARGO_TARGET_DIR=/build/target

# Build identity for /healthz and the GUI footer. The build context carries no
# `.git`, so the commit cannot be read here: CI's image job passes it as a build
# arg, and a bare `docker build` reports `unknown` rather than inventing one.
ARG TATU_BUILD=unknown
ENV TATU_BUILD=${TATU_BUILD}

# Dependency layer (E6): compile the ~136 crates from the manifest + lockfile
# alone, against empty stub sources. Nothing in this layer depends on `src/`,
# `web/` or `openapi.json`, so a code or asset edit never recompiles a
# dependency. The registry and target dir live in BuildKit cache mounts, so
# repeated builds reuse the compiled artefacts even when the layers above
# them are invalidated.
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
  --mount=type=cache,target=/build/target,sharing=locked \
  mkdir -p src /build/empty-data \
  && printf 'fn main() {}\n' > src/main.rs \
  && : > src/lib.rs \
  && cargo build --release --locked

# Application layer: the real sources, then the assets. `web/` and
# `openapi.json` are embedded at compile time (rust-embed + include_str!), so
# the release binary is the entire application — and a GUI-only edit only
# rebuilds this last step.
RUN rm -rf src
COPY build.rs ./build.rs
COPY src ./src
COPY web ./web
COPY openapi.json ./
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
  --mount=type=cache,target=/build/target,sharing=locked \
  # `COPY` preserves the host mtimes of `src/`, which can be *older* than the
  # fingerprints the stub build left in the cache mount — cargo would then
  # call the crate fresh and ship the stub binary. Dropping the local
  # package's artefacts forces a real rebuild while every dependency stays
  # compiled (that is the whole point of the layer above).
  cargo clean --release --package tatu-time \
  && cargo build --release --locked \
  && cp target/release/tatu-time /build/tatu-time

# ---------------------------------------------------------------------------
# Runtime: distroless cc-debian13 — glibc + libgcc + the CA bundle, no shell,
# no package manager, no apt state. The Debian 13 userland matches the builder's
# glibc (a Debian 12 base would be older than the libc the binary links).
# Pinned by digest for reproducibility.
#
# The distroless tag lags trixie-security. This overlay takes the patched
# libzstd1 (CVE-2026-124851) and libssl3t64 (CVE-2026-107494, CVE-2026-124709)
# from the current Debian 13 repository and replaces the copies baked into the
# base image, including their dpkg status fragments so a scanner sees the
# versions that are actually shipped. Remove the overlay once a newer distroless
# digest carries the fixes.
#
# Harden at runtime (compose does this by default):
#   --read-only --cap-drop ALL --security-opt no-new-privileges --tmpfs /tmp
# ---------------------------------------------------------------------------
FROM debian:13-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS runtime-libs

RUN apt-get update \
  && apt-get install -y --no-install-recommends libzstd1 libssl3t64 \
  && rm -rf /var/lib/apt/lists/* \
  && mkdir -p /overlay/usr/lib/x86_64-linux-gnu/engines-3 /overlay/usr/share/doc \
    /overlay/var/lib/dpkg/status.d \
  && cp -a /usr/lib/x86_64-linux-gnu/libzstd.so.1* /overlay/usr/lib/x86_64-linux-gnu/ \
  && cp -a /usr/lib/x86_64-linux-gnu/libcrypto.so.3 /usr/lib/x86_64-linux-gnu/libssl.so.3 \
    /overlay/usr/lib/x86_64-linux-gnu/ \
  && cp -a /usr/lib/x86_64-linux-gnu/engines-3/*.so /overlay/usr/lib/x86_64-linux-gnu/engines-3/ \
  && cp -a /usr/share/doc/libzstd1 /usr/share/doc/libssl3t64 /overlay/usr/share/doc/ \
  && dpkg-query -s libzstd1 > /overlay/var/lib/dpkg/status.d/libzstd1 \
  && dpkg-query -s libssl3t64 > /overlay/var/lib/dpkg/status.d/libssl3t64 \
  && cd /overlay \
  && find usr/lib/x86_64-linux-gnu/libzstd.so.1* usr/share/doc/libzstd1 \
    -type f -exec md5sum {} + > var/lib/dpkg/status.d/libzstd1.md5sums \
  && find usr/lib/x86_64-linux-gnu/libcrypto.so.3 usr/lib/x86_64-linux-gnu/libssl.so.3 \
    usr/lib/x86_64-linux-gnu/engines-3 usr/share/doc/libssl3t64 \
    -type f -exec md5sum {} + > var/lib/dpkg/status.d/libssl3t64.md5sums

FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd

COPY --from=runtime-libs /overlay/ /

LABEL org.opencontainers.image.title="TatuTime" \
  org.opencontainers.image.description="TatuTime timesheet server (API, GUI and contract in one binary)" \
  org.opencontainers.image.vendor="TatuHQ" \
  org.opencontainers.image.licenses="AGPL-3.0-or-later" \
  org.opencontainers.image.url="https://forge.ciurleo.com/tatuhq/TatuTime" \
  org.opencontainers.image.source="https://forge.ciurleo.com/tatuhq/TatuTime" \
  org.opencontainers.image.documentation="https://forge.ciurleo.com/tatuhq/TatuTime#README" \
  org.opencontainers.image.base.name="gcr.io/distroless/cc-debian13:nonroot"

# Fixed uid/gid so bind mounts and volumes have a stable owner. No passwd entry
# is needed: the image runs with a numeric user id.
COPY --from=builder --chown=10001:10001 /build/empty-data /data
COPY --from=builder --chown=10001:10001 /build/empty-data /Backup
COPY --from=builder --chown=10001:10001 /build/tatu-time /usr/local/bin/tatu-time

USER 10001:10001
ENV TATU_DATA_DIR=/data \
  TATU_PORT=8080
EXPOSE 8080
# `/Backup` is where Settings → Backup writes its ZIPs (sibling of the data
# dir). It is a volume so `--read-only` still allows backups; the operator can
# mount a host directory there instead.
VOLUME ["/data", "/Backup"]

# Graceful shutdown on `docker stop` (the server installs its own SIGTERM
# handler and finishes in-flight writes).
STOPSIGNAL SIGTERM

# Container liveness (#94): the same binary probes its own /healthz, so the
# runtime image needs no curl/wget — and distroless has no shell to need one.
HEALTHCHECK --interval=15s --timeout=5s --start-period=10s --retries=3 \
  CMD ["/usr/local/bin/tatu-time", "--health"]

ENTRYPOINT ["/usr/local/bin/tatu-time"]
