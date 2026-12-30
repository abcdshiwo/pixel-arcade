/**
 * 后台错误文案映射：优先按 err.code 判断，其次使用后端返回的中文 err.message。
 * 绝不向用户展示英文内部错误或堆栈信息。
 */
const ADMIN_CODE_MESSAGES = {
  unauthorized: '登录状态已失效，请重新登录',
  forbidden: '没有管理员权限，无法执行此操作',
  not_found: '目标记录不存在或已被删除',
  conflict: '操作冲突，请刷新列表后重试',
  rate_limited: '操作过于频繁，请稍后再试',
  bad_request: '请求参数不正确，请检查输入后重试',
  bad_origin: '请求来源不受信任，请刷新页面后重试',
  internal: '服务器内部错误，请稍后重试',
  unavailable: '服务暂时不可用，请稍后重试',
  timeout: '请求超时，请检查网络后重试',
  network_error: '网络连接失败，请检查网络后重试',
  rom_exists: '该玩家名下已存在同名在架游戏，无法直接恢复',
  removed_by_admin: '该游戏已被管理员下架，普通玩家无法恢复',
}

export function formatAdminError(err, fallback = '操作失败，请稍后重试') {
  if (!err) return fallback
  const code = err.code
  const msg = typeof err.message === 'string' ? err.message.trim() : ''
  const hasChinese = /[\u4e00-\u9fff]/.test(msg)
  if (code && code !== 'request_failed' && code !== 'bad_request' && code !== 'conflict' && ADMIN_CODE_MESSAGES[code]) {
    return hasChinese ? msg : ADMIN_CODE_MESSAGES[code]
  }
  if (hasChinese) return msg
  if (code && ADMIN_CODE_MESSAGES[code]) return ADMIN_CODE_MESSAGES[code]
  return fallback
}
