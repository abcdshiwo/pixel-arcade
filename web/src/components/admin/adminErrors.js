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
  network_error: '网络连接失败，请检查网络后重试',
  timeout: '请求超时，请检查网络后重试',
  rom_exists: '该玩家名下已存在同名在架游戏，无法直接恢复',
  removed_by_admin: '该游戏已被管理员下架，普通玩家无法恢复',
}

export function formatAdminError(err, fallback = '操作失败，请稍后重试') {
  return formatApiError(err, fallback, ADMIN_CODE_OVERRIDES)
}

/**
 * 归类后台接口错误，用于展示 401/403/断网 的差异化提示与操作按钮。
 * @returns {'unauthorized' | 'forbidden' | 'network' | 'other'}
 */
export function classifyAdminError(err) {
  if (!err) return 'other'
  const status = Number(err.status || 0)
  const code = String(err.code || err.data?.code || '')
  if (status === 401 || code === 'unauthorized') return 'unauthorized'
  if (status === 403 || code === 'forbidden') return 'forbidden'
  if (code === 'network_error' || code === 'timeout') return 'network'
  return 'other'
}

export function getAdminErrorBannerMeta(kind) {
  if (kind === 'unauthorized') {
    return {
      title: '登录状态已失效',
      description: '请重新登录管理员账号后再继续操作。',
      primaryLabel: '重新登录',
      retryLabel: '重试',
      testId: 'admin-auth-banner',
    }
  }
  if (kind === 'forbidden') {
    return {
      title: '没有管理员权限',
      description: '当前账号无权访问管理后台功能，请切换管理员账号或返回游戏库。',
      primaryLabel: '返回游戏库',
      retryLabel: '重试',
      testId: 'admin-forbidden-banner',
    }
  }
  if (kind === 'network') {
    return {
      title: '网络连接已中断',
      description: '暂时无法连接服务器，请检查网络连接后重试。',
      primaryLabel: '',
      retryLabel: '全部重试',
      testId: 'admin-network-banner',
    }
  }
  return null
}
