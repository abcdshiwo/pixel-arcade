# ==============================================================================
# 像素游戏厅 · Pixel Arcade 多阶段生产构建镜像
# Stage 1: Vue 3 + Vite 前端构建 (node:24-bookworm-slim)
# Stage 2: Rust 工作区双二进制构建 (rust:bookworm -> pixel-arcade & pixel-arcade-cli)
# Stage 3: 最小化非 root 运行时镜像 (debian:bookworm-slim)
#
# 注意：
# - data/bios 严禁打入镜像层；如需 BIOS 请在运行时以只读卷挂载至 /app/data/bios:ro
# - 镜像内含 18 款第三方开源模拟器核心（其中 8 款禁止商用，4 款禁止募捐），
#   随镜像一并分发 LICENSE、THIRD_PARTY_NOTICES.md 与 THIRD_PARTY_LICENSES/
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

# 字体包说明（供 pa-server OG 分享图 ab_glyph 矢量轮廓回退链使用）：
# - fonts-noto-cjk     : 简中/繁中/日文/韩文 (NotoSansCJK-Regular.ttc)
# - fonts-noto-core    : 符号与多语种补充 (NotoSansSymbols / NotoSansSymbols2)
# - fonts-symbola      : 矢量轮廓符号与单色 emoji (Symbola_hint.ttf，ab_glyph 可直接光栅化)
# - fonts-dejavu-core  : 拉丁字符兜底 (DejaVuSans.ttf)
# 注：fonts-noto-color-emoji 为 CBDT 位图字体，ab_glyph 无法读取轮廓字形，故优先安装 fonts-symbola。
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        fonts-noto-cjk \
        fonts-noto-core \
        fonts-symbola \
        fonts-dejavu-core \
        gosu \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 pixel \
    && useradd --system --uid 10001 --gid pixel --home-dir /app --shell /usr/sbin/nologin pixel \
    && mkdir -p /app/web /app/data/bios/arcade /app/data/bios/fds /app/data/bios/psx /data/library-assets /data/saves \
    && chown -R pixel:pixel /app /data \
    && printf '%s\n' \
        '#!/bin/sh' \
        'set -eu' \
        'ASSET_DIR="${LIBRARY_ASSET_ROOT:-/data/library-assets}"' \
        'SAVES_TARGET="${SAVES_DIR:-/data/saves}"' \
        'mkdir -p "${ASSET_DIR}" "${SAVES_TARGET}"' \
        'if [ -n "${S3_STAGING_DIR:-}" ]; then' \
        '  mkdir -p "${S3_STAGING_DIR}"' \
        'fi' \
        'if [ "$(id -u)" = "0" ]; then' \
        '  for dir in /data "${ASSET_DIR}" "${SAVES_TARGET}" ${S3_STAGING_DIR:+"${S3_STAGING_DIR}"}; do' \
        '    [ -d "${dir}" ] || continue' \
        '    owner_uid="$(stat -c "%u" "${dir}")"' \
        '    if [ "${owner_uid}" != "10001" ]; then' \
        '      chown -R pixel:pixel "${dir}"' \
        '    fi' \
        '  done' \
        '  exec gosu pixel "$@"' \
        'fi' \
        'exec "$@"' \
        > /usr/local/bin/docker-entrypoint.sh \
    && chmod +x /usr/local/bin/docker-entrypoint.sh

WORKDIR /app

# 直接通过 COPY --chown 设定属主，避免后续 RUN chown -R 复制整份 117MB 核心层
COPY --chown=pixel:pixel --from=rust-builder /app/target/release/pixel-arcade /app/pixel-arcade
COPY --chown=pixel:pixel --from=rust-builder /app/target/release/pixel-arcade-cli /app/pixel-arcade-cli
COPY --chown=pixel:pixel --from=web-builder /app/web/dist /app/web/dist
COPY --chown=pixel:pixel data/cores /app/data/cores
COPY --chown=pixel:pixel contracts /app/contracts
COPY --chown=pixel:pixel LICENSE THIRD_PARTY_NOTICES.md /app/
COPY --chown=pixel:pixel THIRD_PARTY_LICENSES /app/THIRD_PARTY_LICENSES

ENV PATH="/app:${PATH}" \
    HOST=0.0.0.0 \
    PORT=3000 \
    RUST_LOG=info,pa_server=info,pa_storage=info \
    WEB_DIST_DIR=/app/web/dist \
    CORES_DIR=/app/data/cores \
    BIOS_DIR=/app/data/bios \
    STORAGE_BACKEND=local \
    LIBRARY_ASSET_ROOT=/data/library-assets \
    SAVES_DIR=/data/saves \
    TRUST_PROXY_HEADERS=false \
    TRUSTED_PROXY_HOPS=1

EXPOSE 3000

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD sh -c 'curl -fsS "http://127.0.0.1:${PORT:-3000}/api/ready" | grep -Eq "\"ok\"[[:space:]]*:[[:space:]]*true"' || exit 1

ENTRYPOINT ["/usr/local/bin/docker-entrypoint.sh"]
CMD ["/app/pixel-arcade"]
