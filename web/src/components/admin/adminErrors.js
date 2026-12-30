import { formatApiError } from '../../api/client.js'

/**
 * 后台错误文案映射：统一复用 api/client.js 的 formatApiError，
 * 仅覆盖后台语义更精准的提示。
 */
const ADMIN_CODE_OVERRIDES = {
  unauthorized: '登录状态已失效，请重新登录',
  forbidden: '没有管理员权限，无法执行此操作',
  not_found: '目标记录不存在或已被删除',
  conflict: '操作冲突，请刷新列表后重试',
  rate_limited: '操作过于频繁，请稍后再试',
  bad_request: '请求参数不正确，请检查输入后重试',
  rom_exists: '该玩家名下已存在同名在架游戏，无法直接恢复',
  removed_by_admin: '该游戏已被管理员下架，普通玩家无法恢复',
}

export function formatAdminError(err, fallback = '操作失败，请稍后重试') {
  return formatApiError(err, fallback, ADMIN_CODE_OVERRIDES)
}
