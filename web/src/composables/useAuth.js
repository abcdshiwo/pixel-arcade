import { ref, computed } from 'vue'
import { api, onAuthExpired } from '../api/client.js'
import { safeSetItem } from '../utils/safeStorage.js'
import { clearAllRoomSessionData } from '../utils/roomTicket.js'

/**
 * 全局唯一登录态来源（符合 CONTRACT §9）。
 * 支持多标签页同步（BroadcastChannel + localStorage storage 事件兜底）
 * 以及 api/client.js 的全局 401 自动清空。
 */

const CHANNEL_NAME = 'pa-auth-sync'
const STORAGE_SYNC_KEY = 'pa-auth-sync-event'

const user = ref(null)
const loading = ref(true)
let primed = false
let inFlightRefresh = null
let authVersion = 0
let syncInitialized = false
let broadcastChannel = null
let unsubscribeAuthExpired = null

function broadcastAuthChange(type, userId = null) {
  const payload = {
    type,
    userId,
    ts: Date.now(),
    nonce: Math.random().toString(36).slice(2, 10),
  }
  if (broadcastChannel) {
    try {
      broadcastChannel.postMessage(payload)
    } catch {}
  }
  safeSetItem('local', STORAGE_SYNC_KEY, JSON.stringify(payload))
}

function handleExternalAuthSync(payload) {
  if (!payload || typeof payload !== 'object') return
  if (payload.type === 'logout' || payload.type === 'expired') {
    authVersion++
    user.value = null
    loading.value = false
    inFlightRefresh = null
    clearAllRoomSessionData()
    return
  }
  refresh({ broadcast: false })
}

function initSyncOnce() {
  if (syncInitialized) return
  syncInitialized = true

  if (typeof window !== 'undefined' && typeof BroadcastChannel === 'function') {
    try {
      broadcastChannel = new BroadcastChannel(CHANNEL_NAME)
      broadcastChannel.unref?.()
      broadcastChannel.onmessage = (event) => {
        handleExternalAuthSync(event?.data)
      }
    } catch {
      broadcastChannel = null
    }
  }

  if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
    window.addEventListener('storage', (event) => {
      if (event.key !== STORAGE_SYNC_KEY || !event.newValue) return
      try {
        handleExternalAuthSync(JSON.parse(event.newValue))
      } catch {}
    })
  }

  if (typeof onAuthExpired === 'function' && !unsubscribeAuthExpired) {
    unsubscribeAuthExpired = onAuthExpired(() => {
      if (user.value !== null) {
        authVersion++
        user.value = null
        loading.value = false
        clearAllRoomSessionData()
        broadcastAuthChange('expired', null)
      } else {
        clearAllRoomSessionData()
        loading.value = false
      }
    })
  }
}

async function refresh({ broadcast = false } = {}) {
  if (inFlightRefresh) return inFlightRefresh
  const startVersion = authVersion
  const task = (async () => {
    try {
      const data = await api.me()
      if (startVersion !== authVersion) return user.value
      const nextUser = data?.user ?? null
      user.value = nextUser
      if (broadcast) {
        broadcastAuthChange(nextUser ? 'login' : 'logout', nextUser?.id ?? null)
      }
      return nextUser
    } catch {
      if (startVersion !== authVersion) return user.value
      user.value = null
      return null
    } finally {
      loading.value = false
      if (inFlightRefresh === task) {
        inFlightRefresh = null
      }
    }
  })()
  inFlightRefresh = task
  return task
}

export function useAuth() {
  initSyncOnce()
  if (!primed) {
    primed = true
    refresh()
  }

  async function login(username, password) {
    const prevId = user.value?.id ?? null
    const res = await api.login(username, password)
    const u = res?.user ?? res ?? null
    if (prevId !== null && u?.id !== prevId) clearAllRoomSessionData()
    authVersion++
    inFlightRefresh = null
    user.value = u
    loading.value = false
    broadcastAuthChange('login', u?.id ?? null)
    return u
  }

  async function register(username, password) {
    const prevId = user.value?.id ?? null
    const res = await api.register(username, password)
    const u = res?.user ?? res ?? null
    if (prevId !== null && u?.id !== prevId) clearAllRoomSessionData()
    authVersion++
    inFlightRefresh = null
    user.value = u
    loading.value = false
    broadcastAuthChange('login', u?.id ?? null)
    return u
  }

  async function logout() {
    try {
      await api.logout()
    } finally {
      authVersion++
      inFlightRefresh = null
      user.value = null
      loading.value = false
      clearAllRoomSessionData()
      broadcastAuthChange('logout', null)
    }
  }

  return {
    user: computed(() => user.value),
    ready: computed(() => !loading.value),
    loading: computed(() => loading.value),
    isAuthed: computed(() => !!user.value),
    isAdmin: computed(() => user.value?.role === 'admin'),
    login,
    register,
    logout,
    refresh,
  }
}
