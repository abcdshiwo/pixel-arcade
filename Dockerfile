# ==============================================================================
# 像素游戏厅 · Pixel Arcade 多阶段生产构建镜像
# Stage 1: Vue 3 + Vite 前端构建 (node:24-bookworm-slim)
# Stage 2: Rust 工作区双二进制构建 (rust:bookworm -> pixel-arcade & pixel-arcade-cli)
# Stage 3: 最小化非 root 运行时镜像 (debian:bookworm-slim)
# ==============================================================================

# ------------------------------------------------------------------------------
# Stage 1: 构建前端静态 SPA 资源
# ------------------------------------------------------------------------------
FROM node:24-bookworm-slim AS web-builder

WORKDIR /app/web
COPY web/package*.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

# ------------------------------------------------------------------------------
# Stage 2: 构建 Rust 服务端网关与多核运维 CLI
# ------------------------------------------------------------------------------
FROM rust:bookworm AS rust-builder

WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY migrations ./migrations
COPY crates ./crates

RUN cargo build --release --bins \
    && strip /app/target/release/pixel-arcade /app/target/release/pixel-arcade-cli

# ------------------------------------------------------------------------------
# Stage 3: 生产运行时环境
# ------------------------------------------------------------------------------
FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        fonts-wqy-microhei \
        gosu \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 pixel \
    && useradd --system --uid 10001 --gid pixel --home-dir /app --shell /usr/sbin/nologin pixel \
    && mkdir -p /app/web /app/data /app/migrations /data/library-assets /data/saves \
    && printf '%s\n' \
        '#!/bin/sh' \
        'set -eu' \
        'mkdir -p "${LIBRARY_ASSET_ROOT:-/data/library-assets}" "${SAVES_DIR:-/data/saves}"' \
        'if [ "$(id -u)" = "0" ]; then' \
        '  chown -R pixel:pixel /data "${LIBRARY_ASSET_ROOT:-/data/library-assets}" "${SAVES_DIR:-/data/saves}" 2>/dev/null || true' \
        '  exec gosu pixel "$@"' \
        'fi' \
        'exec "$@"' \
        > /usr/local/bin/docker-entrypoint.sh \
    && chmod +x /usr/local/bin/docker-entrypoint.sh

WORKDIR /app

COPY --chown=pixel:pixel --from=rust-builder /app/target/release/pixel-arcade /app/pixel-arcade
COPY --chown=pixel:pixel --from=rust-builder /app/target/release/pixel-arcade-cli /app/pixel-arcade-cli
COPY --chown=pixel:pixel migrations /app/migrations
COPY --chown=pixel:pixel --from=web-builder /app/web/dist /app/web/dist
COPY --chown=pixel:pixel data/cores /app/data/cores
COPY --chown=pixel:pixel data/bios /app/data/bios

RUN chown -R pixel:pixel /app /data

ENV PATH="/app:${PATH}" \
    HOST=0.0.0.0 \
    PORT=3000 \
    RUST_LOG=info,pa_server=info,pa_storage=info \
    WEB_DIST_DIR=/app/web/dist \
    CORES_DIR=/app/data/cores \
    BIOS_DIR=/app/data/bios \
    STORAGE_BACKEND=local \
    LIBRARY_ASSET_ROOT=/data/library-assets \
    SAVES_DIR=/data/saves

EXPOSE 3000

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD curl -fsS "http://127.0.0.1:${PORT:-3000}/api/health" || exit 1

ENTRYPOINT ["/usr/local/bin/docker-entrypoint.sh"]
CMD ["/app/pixel-arcade"]
