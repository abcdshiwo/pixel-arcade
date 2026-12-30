#!/usr/bin/env sh
# ==============================================================================
# 像素游戏厅 · Pixel Arcade 生产就绪检查探针脚本
# 默认探测 /api/ready（检查进程与数据库连接，失败返回 503）；
# 若仅需探测进程存活，可传入 PIXEL_ARCADE_HEALTH_URL=http://127.0.0.1:3000/api/health
# ==============================================================================
set -eu

HEALTH_URL="${PIXEL_ARCADE_HEALTH_URL:-http://127.0.0.1:3000/api/ready}"
TIMEOUT_SECONDS="${PIXEL_ARCADE_HEALTH_TIMEOUT:-5}"

RESPONSE="$(curl -fsS --max-time "${TIMEOUT_SECONDS}" "${HEALTH_URL}")"

if printf '%s' "${RESPONSE}" | grep -Eq '"ok"[[:space:]]*:[[:space:]]*true'; then
  printf 'OK: %s -> %s\n' "${HEALTH_URL}" "${RESPONSE}"
  exit 0
fi

printf 'UNHEALTHY: unexpected response from %s -> %s\n' "${HEALTH_URL}" "${RESPONSE}" >&2
exit 1
