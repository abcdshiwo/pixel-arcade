#!/usr/bin/env sh
# ==============================================================================
# 像素游戏厅 · Pixel Arcade 生产健康检查探针脚本
# 用法：./deploy/healthcheck.sh 或 PIXEL_ARCADE_HEALTH_URL=https://arcade.example.com/api/health ./deploy/healthcheck.sh
# ==============================================================================
set -eu

HEALTH_URL="${PIXEL_ARCADE_HEALTH_URL:-http://127.0.0.1:3000/api/health}"
TIMEOUT_SECONDS="${PIXEL_ARCADE_HEALTH_TIMEOUT:-5}"

RESPONSE="$(curl -fsS --max-time "${TIMEOUT_SECONDS}" "${HEALTH_URL}")"

case "${RESPONSE}" in
  *ok*|*healthy*|*true*)
    printf 'OK: %s -> %s\n' "${HEALTH_URL}" "${RESPONSE}"
    exit 0
    ;;
  *)
    printf 'UNHEALTHY: unexpected response from %s -> %s\n' "${HEALTH_URL}" "${RESPONSE}" >&2
    exit 1
    ;;
esac
