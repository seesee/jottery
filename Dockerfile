# Base images are pinned by digest, so a retagged image can't change a release and a
# tag can be rebuilt identically. Dependabot's docker updates keep them current.

# -----------------------------
# Stage 1: Build the Svelte web client
# -----------------------------
# The two Node stages only produce static files, so they run on the build machine's
# own architecture ($BUILDPLATFORM) whatever the image is for. That is what lets them
# use a Node image with no linux/arm/v7 build, and it keeps npm out of emulation.
# The major has to match .nvmrc, which every test job uses, so that the release is
# built by the Node that was tested. scripts/check-node-version.sh checks it.
FROM --platform=$BUILDPLATFORM node:24-bookworm-slim@sha256:57701ab7c5e907b8a28c043c4ae5dad66156fc2016bc05602f07d688cf2c0202 AS web-builder
WORKDIR /app

# Registry fetches intermittently time out; raise npm's fetch timeouts/retries and
# retry the install once.
ENV npm_config_fetch_retries=5 \
    npm_config_fetch_retry_mintimeout=20000 \
    npm_config_fetch_retry_maxtimeout=120000 \
    npm_config_fetch_timeout=600000

# Only copy web client deps first for caching
COPY package.json package-lock.json ./
# Lifecycle scripts stay off: the build doesn't need them, and they would run
# third-party code with access to everything in this stage.
RUN npm ci --ignore-scripts || npm ci --ignore-scripts

# Copy rest of web client source
COPY src ./src
COPY ink ./ink
COPY public ./public
COPY index.html .
COPY tsconfig.json .
COPY svelte.config.js .
COPY tailwind.config.js .
COPY postcss.config.js .
COPY tsconfig.node.json .
COPY vite.config.ts .

RUN npm run build

# -----------------------------
# Stage 2: Build the Admin Dashboard
# -----------------------------
FROM --platform=$BUILDPLATFORM node:24-bookworm-slim@sha256:57701ab7c5e907b8a28c043c4ae5dad66156fc2016bc05602f07d688cf2c0202 AS admin-builder
WORKDIR /app/admin

# Same npm network hardening as the web-builder stage (see above)
ENV npm_config_fetch_retries=5 \
    npm_config_fetch_retry_mintimeout=20000 \
    npm_config_fetch_retry_maxtimeout=120000 \
    npm_config_fetch_timeout=600000

# Copy admin dashboard deps first for caching
COPY admin/package.json admin/package-lock.json ./
RUN npm ci --ignore-scripts || npm ci --ignore-scripts

# Copy rest of admin dashboard source
COPY admin/src ./src
COPY admin/index.html .
COPY admin/tsconfig.json .
COPY admin/svelte.config.js .
COPY admin/tailwind.config.js .
COPY admin/postcss.config.js .
COPY admin/vite.config.ts .

RUN npm run build

# -----------------------------
# Stage 3: Build the Rust server (using cargo-chef for dependency caching)
# -----------------------------
# The version has to match server/rust-toolchain.toml, so that the tests run on the
# compiler that builds the release, and tui/rust-toolchain.toml, so that the project
# has one compiler. scripts/check-rust-toolchain.sh checks both.
# bookworm, to match the runtime image below: a newer distribution's glibc would stop
# the binaries starting there.
#
# Like the Node stages, these run on the build machine's own architecture, and
# cross-compile for the image's: under emulation the same work took 30 minutes with
# a build cache and over two hours without.
FROM --platform=$BUILDPLATFORM rust:1.100.1-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85 AS chef
WORKDIR /app
# Pinned, with its lock file, so that a release can be rebuilt. Dependabot can't see
# this version: scripts/check-tool-pins.py reports when it falls behind.
RUN cargo install cargo-chef --locked --version 0.1.78

FROM chef AS planner
WORKDIR /app/server
COPY server/ .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS server-builder
# The server finds the dashboard at CARGO_MANIFEST_DIR/../admin/dist, a path fixed at
# compile time (server/src/app.rs). Compiled in /app/server, that is /app/admin/dist,
# where the runtime stage copies the dashboard: move both or neither. docker-check
# fails if they disagree.
WORKDIR /app/server

# Tell SQLx to run in offline mode during compile
ENV SQLX_OFFLINE=true

# Each platform's Rust target, and the C compiler that builds SQLite and links. The
# build machine's own compiler already has its platform's name; the others come from
# Debian, for the same glibc as the runtime image.
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER=arm-linux-gnueabihf-gcc
ARG TARGETPLATFORM
RUN set -e; \
    case "$TARGETPLATFORM" in \
      linux/amd64)  target=x86_64-unknown-linux-gnu;      arch=amd64 ;; \
      linux/arm64*) target=aarch64-unknown-linux-gnu;     arch=arm64 ;; \
      linux/arm/v7) target=armv7-unknown-linux-gnueabihf; arch=armhf ;; \
      *) echo "Jottery has no build for $TARGETPLATFORM" >&2; exit 1 ;; \
    esac; \
    echo "$target" > /rust-target; \
    rustup target add "$target"; \
    if [ "$arch" != "$(dpkg --print-architecture)" ]; then \
      apt-get update; \
      apt-get install -y --no-install-recommends "crossbuild-essential-$arch"; \
      rm -rf /var/lib/apt/lists/*; \
    fi

# Copy the recipe and build dependencies (this layer will be cached)
COPY --from=planner /app/server/recipe.json recipe.json
RUN cargo chef cook --release --locked --target "$(cat /rust-target)" --recipe-path recipe.json

# Now copy the actual source code and build
COPY server/ .
RUN cargo build --release --locked --target "$(cat /rust-target)" --bin jottery-server --bin jottery-admin \
    && mkdir /out \
    && cp "target/$(cat /rust-target)/release/jottery-server" "target/$(cat /rust-target)/release/jottery-admin" /out/

# -----------------------------
# Stage 4: Caddy, the only component that faces the internet
# -----------------------------
# Taken from the official image because Debian's package is frozen at 2.6.2 from
# 2022. The binary is static, so it runs on bookworm-slim on all three platforms.
FROM caddy:2.11.9-alpine@sha256:003a97808e781aa9f7e75cc2f43d34d461099031faf5e20faefb9f61126836f0 AS caddy
# Copying the contents leaves behind the official binary's file capability, which
# it only needs to bind low ports. This image listens on 8088.
RUN cat /usr/bin/caddy > /tmp/caddy && chmod 0755 /tmp/caddy

# -----------------------------
# Stage 5: Final unified runtime image (Caddy + Server)
# -----------------------------
FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c

# source ties the package on ghcr.io to this repository, which shows the
# repository's README and visibility there.
LABEL org.opencontainers.image.source="https://github.com/seesee/jottery" \
      org.opencontainers.image.title="Jottery" \
      org.opencontainers.image.description="Privacy-focused, self-hosted notes: the sync server, web client and dashboards" \
      org.opencontainers.image.licenses="MIT"

WORKDIR /app

RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates \
    && rm -rf /var/lib/apt/lists/*

# Both services run as this user. The id is fixed so that a volume's ownership
# survives an image rebuild, and scripts/docker-entrypoint.sh has to match it.
RUN groupadd --gid 10001 jottery \
    && useradd --uid 10001 --gid 10001 --no-create-home --home-dir /app/data \
         --shell /usr/sbin/nologin jottery

# -----------------------------
# Copy server + web client + admin dashboard
# -----------------------------
COPY --from=caddy          /tmp/caddy /usr/bin/caddy
COPY --from=server-builder /out/jottery-server /usr/local/bin/jottery-server
# The supported way back in if the dashboard can't be used: see "Recovering access" in the README
COPY --from=server-builder /out/jottery-admin /usr/local/bin/jottery-admin
COPY --from=web-builder    /app/dist ./dist
# /app/admin/dist: where the server, compiled in /app/server, looks for it (see
# server-builder)
COPY --from=admin-builder  /app/admin/dist ./admin/dist

# -----------------------------
# Persistent data directory
# -----------------------------
# Everything else stays owned by root, so the services can't rewrite the web bundle
# that every client loads. This comes before VOLUME so a new volume inherits it.
RUN mkdir -p /app/data && chown jottery:jottery /app/data
VOLUME ["/app/data"]

# -----------------------------
# Caddyfile
# -----------------------------
RUN mkdir -p /etc/caddy
COPY Caddyfile /etc/caddy/Caddyfile

# -----------------------------
# Runtime environment
# -----------------------------
ENV DATABASE_URL=/app/data/jottery.db
# The bundled Caddy is the one proxy in front of the server. It replaces any
# X-Forwarded-For a client sends, and port 3030 is never published.
ENV TRUSTED_PROXY_HOPS=1
# Caddy needs somewhere writable. It keeps nothing there worth persisting: this image
# doesn't terminate TLS, and the Caddyfile is the whole configuration.
ENV XDG_CONFIG_HOME=/tmp/caddy/config
ENV XDG_DATA_HOME=/tmp/caddy/data

# Expose only the Caddy HTTP port
EXPOSE 8088

# -----------------------------
# Start both jottery-server & Caddy
# -----------------------------
COPY scripts/docker-entrypoint.sh /usr/local/bin/docker-entrypoint
COPY scripts/docker-healthcheck.sh /usr/local/bin/docker-healthcheck

# The start period allows for database migrations after an upgrade
HEALTHCHECK --interval=30s --timeout=5s --start-period=60s --retries=3 \
  CMD ["/usr/local/bin/docker-healthcheck"]

# No USER here: the entrypoint starts as root only to take ownership of volumes
# written by earlier images, then drops to the jottery user before anything runs.
ENTRYPOINT ["/usr/local/bin/docker-entrypoint"]
