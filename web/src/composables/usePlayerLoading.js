import { computed, ref } from 'vue'
import { formatApiError, localizeApiError } from '../api/client.js'
import { fmtSize } from '../utils/format.js'

const STAGE_LABELS = {
  meta: '正在获取游戏信息…',
  rom: '正在下载游戏文件…',
  bios: '正在下载运行依赖…',
  'core-js': '正在下载模拟器组件…',
  'core-wasm': '正在下载模拟器…',
  boot: '正在启动游戏…',
}

/**
 * Formats an API / artifact download error into friendly Chinese copy without
 * exposing internal URLs, raw HTTP statuses, or stack/SQL messages.
 */
export function formatPlayerError(err, { isRoomMode = false } = {}) {
  const status = Number(err?.status || 0)
  const code = err?.code || ''

  if (code === 'guest_play_disabled' || status === 401) {
    if (!isRoomMode) {
      return {
        message: '请先登录后再游玩此游戏',
        code: code || 'unauthorized',
        status,
        needsLogin: true,
        canRetry: false,
      }
    }
  }

  if (code === 'room_not_found') {
    return { message: '未找到该房间，请核对房间码', code, status, needsLogin: false, canRetry: false }
  }
  if (code === 'room_closed') {
    return { message: '这个房间已经结束啦', code, status, needsLogin: false, canRetry: false }
  }
  if (code === 'netplay_disabled') {
    return { message: '管理员已关闭联机功能', code, status, needsLogin: false, canRetry: false }
  }
  if (code === 'not_found' || status === 404) {
    return {
      message: isRoomMode ? '房间不存在或已关闭' : '未找到该游戏或你无权访问',
      code: code || 'not_found',
      status,
      needsLogin: false,
      canRetry: false,
    }
  }
  if (code === 'forbidden' || status === 403) {
    return {
      message: '无权访问该游戏，请确认账号权限或联系房主',
      code: code || 'forbidden',
      status,
      needsLogin: false,
      canRetry: false,
    }
  }
  if (code === 'network_error') {
    return {
      message: '网络连接失败，请检查网络后重试',
      code,
      status,
      needsLogin: false,
      canRetry: true,
    }
  }
  if (code === 'timeout') {
    return {
      message: '请求超时，请检查网络后重试',
      code,
      status,
      needsLogin: false,
      canRetry: true,
    }
  }
  if (status >= 500 || code === 'internal' || code === 'unavailable') {
    return {
      message: '服务暂时不可用，下载游戏失败，请重试',
      code: code || 'unavailable',
      status,
      needsLogin: false,
      canRetry: true,
    }
  }

  const rawMsg = typeof err?.message === 'string' ? err.message.trim() : ''
  // Never show raw `fetch /api/... → 500` or English internal errors to players.
  const message = (!rawMsg || /^fetch\s+\S+/i.test(rawMsg))
    ? localizeApiError(status, null, code)
    : formatApiError(err, localizeApiError(status, null, code))
  return {
    message,
    code: code || 'request_failed',
    status,
    needsLogin: false,
    canRetry: true,
  }
}

export function usePlayerLoading() {
  const stage = ref('meta')
  const fileProgress = ref(new Map())
  const activeUrl = ref('')

  function reset() {
    stage.value = 'meta'
    fileProgress.value = new Map()
    activeUrl.value = ''
  }

  function setStage(nextStage) {
    if (stage.value !== nextStage) {
      stage.value = nextStage
      activeUrl.value = ''
    }
  }

  function isCoreStage(s) {
    return s === 'core-js' || s === 'core-wasm'
  }

  function reportProgress(info) {
    if (!info || typeof info !== 'object') return
    const nextStage = info.stage || stage.value
    const prevStage = stage.value
    if (info.stage) {
      // Keep the primary core-wasm progress visible if core-js finishes alongside it.
      if (!(prevStage === 'core-wasm' && nextStage === 'core-js')) {
        stage.value = nextStage
      }
    }
    const key = info.url || info.fileName || nextStage || 'asset'
    const next = new Map(fileProgress.value)
    next.set(key, {
      loaded: Number(info.loaded) || 0,
      total: Number(info.total) || 0,
      percent: typeof info.percent === 'number' ? info.percent : null,
      stage: nextStage,
      cached: Boolean(info.cached),
    })
    fileProgress.value = next

    const activeEntry = activeUrl.value ? next.get(activeUrl.value) : null
    if (
      activeEntry
      && isCoreStage(activeEntry.stage)
      && nextStage === 'core-js'
      && activeEntry.stage === 'core-wasm'
      && activeEntry.percent !== 100
    ) {
      return
    }
    activeUrl.value = key
  }

  const activeItem = computed(() => {
    const map = fileProgress.value
    if (activeUrl.value && map.has(activeUrl.value)) {
      const entry = map.get(activeUrl.value)
      if (!stage.value || entry.stage === stage.value || (isCoreStage(stage.value) && isCoreStage(entry.stage))) {
        return entry
      }
    }
    return null
  })

  const percent = computed(() => {
    const item = activeItem.value
    if (!item) return null
    if (typeof item.percent === 'number') {
      return Math.max(0, Math.min(100, Math.round(item.percent)))
    }
    return null
  })

  const stageLabel = computed(() => {
    const item = activeItem.value
    if (item?.cached && item.percent === 100) return '已从本地缓存读取，正在准备…'
    return STAGE_LABELS[stage.value] || '正在加载游戏…'
  })

  const detailText = computed(() => {
    const item = activeItem.value
    if (!item || item.cached) return ''
    if (item.total > 0 && item.loaded <= item.total) {
      return `${fmtSize(item.loaded)} / ${fmtSize(item.total)}`
    }
    if (item.loaded > 0) {
      return fmtSize(item.loaded)
    }
    return ''
  })

  return {
    stage,
    percent,
    stageLabel,
    detailText,
    reset,
    setStage,
    reportProgress,
  }
}
