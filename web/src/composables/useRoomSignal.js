// Thin WebSocket client for /api/rooms/:code/ws. Exposes an on/off event bus
// so Player.vue / usePlayerRoom.js can hook 'welcome', 'peer-joined',
// 'peer-left', 'chat', 'offer', 'answer', 'ice', 'room-closed', and close-code
// terminal events without caring about wire format.
//
// Auth contract (CONTRACT §6):
// - Passwords are NEVER sent on the WebSocket query string.
// - Non-host/non-admin connections pass an HMAC ticket via `?ticket=...`.

import { ref } from 'vue'
import { safeGetItem, safeSetItem } from '../utils/safeStorage.js'

const WS_CLIENT_ID_KEY = 'arcade:ws-client-id'
const RECONNECT_BASE_MS = 1_000
const RECONNECT_MAX_MS = 15_000
const RECONNECT_JITTER_RATIO = 0.2

export const WS_CLOSE_CODES = Object.freeze({
  SUPERSEDED: 4000,
  INVALID_TICKET: 4001,
  FORBIDDEN: 4003,
  ROOM_CLOSED: 4004,
  RATE_LIMITED: 4008,
  ROOM_FULL: 4009,
  ACCOUNT_DISABLED: 4010,
  SLOW_CLIENT: 1008,
  INTERNAL_ERROR: 1011,
})

function generateClientId() {
  try {
    if (typeof globalThis.crypto?.randomUUID === 'function') {
      return globalThis.crypto.randomUUID()
    }
  } catch {}
  return `tab-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`
}

function resolveTabClientId(explicitClientId = '') {
  const trimmed = typeof explicitClientId === 'string' ? explicitClientId.trim().slice(0, 64) : ''
  if (trimmed) return trimmed
  const stored = safeGetItem('session', WS_CLIENT_ID_KEY, '')
  if (stored && stored.trim()) return stored.trim().slice(0, 64)
  const created = generateClientId()
  safeSetItem('session', WS_CLIENT_ID_KEY, created)
  return created
}

export function computeReconnectDelay(attempt, {
  baseMs = RECONNECT_BASE_MS,
  maxMs = RECONNECT_MAX_MS,
  random = Math.random,
} = {}) {
  const exp = Math.max(0, attempt - 1)
  const raw = Math.min(maxMs, baseMs * (2 ** exp))
  const r = Number.isFinite(random()) ? random() : 0.5
  const jitter = 1 + (r * 2 - 1) * RECONNECT_JITTER_RATIO
  return Math.max(Math.round(baseMs * 0.5), Math.min(maxMs, Math.round(raw * jitter)))
}

export function useRoomSignal({
  code,
  ticket = '',
  clientId = '',
  reconnectBaseMs = RECONNECT_BASE_MS,
  reconnectMaxMs = RECONNECT_MAX_MS,
  random = Math.random,
} = {}) {
  const connected = ref(false)
  const listeners = new Map()   // event → Set<fn>
  const tabClientId = resolveTabClientId(clientId)
  let currentTicket = typeof ticket === 'string' ? ticket.trim() : ''
  let ws = null
  let closedByUs = false
  let roomClosedEmitted = false
  let reconnectTimer = null
  let reconnectAttempts = 0
  let visibilityAttached = false

  function on(event, fn) {
    let s = listeners.get(event)
    if (!s) { s = new Set(); listeners.set(event, s) }
    s.add(fn)
    return () => s.delete(fn)
  }
  function emit(event, msg) {
    const s = listeners.get(event)
    if (s) for (const fn of s) { try { fn(msg) } catch (e) { console.warn('[signal] handler error', e) } }
  }

  function clearReconnectTimer() {
    if (reconnectTimer) {
      clearTimeout(reconnectTimer)
      reconnectTimer = null
    }
  }

  function detachSocketHandlers(socket) {
    if (!socket) return
    try {
      socket.onopen = null
      socket.onmessage = null
      socket.onerror = null
      socket.onclose = null
    } catch {}
  }

  function setTicket(nextTicket) {
    currentTicket = typeof nextTicket === 'string' ? nextTicket.trim() : ''
  }

  function send(msg) {
    if (!ws || ws.readyState !== WebSocket.OPEN) return false
    try { ws.send(JSON.stringify(msg)); return true } catch { return false }
  }

  function sendLeave() {
    return send({ type: 'leave' })
  }

  function onVisibilityChange() {
    if (
      typeof document !== 'undefined' &&
      document.visibilityState === 'visible' &&
      !closedByUs &&
      !ws
    ) {
      clearReconnectTimer()
      connect()
    }
  }

  function attachVisibilityWakeup() {
    if (
      visibilityAttached ||
      typeof document === 'undefined' ||
      typeof document.addEventListener !== 'function'
    ) {
      return
    }
    document.addEventListener('visibilitychange', onVisibilityChange)
    visibilityAttached = true
  }

  function detachVisibilityWakeup() {
    if (
      !visibilityAttached ||
      typeof document === 'undefined' ||
      typeof document.removeEventListener !== 'function'
    ) {
      return
    }
    document.removeEventListener('visibilitychange', onVisibilityChange)
    visibilityAttached = false
  }

  function stopTerminal() {
    closedByUs = true
    clearReconnectTimer()
    detachVisibilityWakeup()
  }

  function scheduleReconnect(minDelayMs = 0) {
    if (closedByUs || reconnectTimer) return
    reconnectAttempts += 1
    const delay = Math.max(
      minDelayMs,
      computeReconnectDelay(reconnectAttempts, {
        baseMs: reconnectBaseMs,
        maxMs: reconnectMaxMs,
        random,
      }),
    )
    reconnectTimer = setTimeout(() => {
      reconnectTimer = null
      if (!closedByUs) connect()
    }, delay)
  }

  function connect() {
    if (ws) return
    closedByUs = false
    roomClosedEmitted = false
    clearReconnectTimer()
    attachVisibilityWakeup()
    const proto = location.protocol === 'https:' ? 'wss' : 'ws'
    const params = new URLSearchParams()
    if (currentTicket) params.set('ticket', currentTicket)
    if (tabClientId) params.set('clientId', tabClientId)
    const qs = params.toString()
    const url = `${proto}://${location.host}/api/rooms/${encodeURIComponent(code)}/ws${qs ? `?${qs}` : ''}`
    const socket = new WebSocket(url)
    ws = socket

    socket.onopen = () => {
      if (ws !== socket || closedByUs) return
      reconnectAttempts = 0
      connected.value = true
    }
    socket.onmessage = (evt) => {
      if (ws !== socket || closedByUs) return
      let msg
      try { msg = JSON.parse(evt.data) } catch { return }
      if (!msg || typeof msg.type !== 'string') return
      if (msg.type === 'room-closed') {
        stopTerminal()
        if (roomClosedEmitted) return
        roomClosedEmitted = true
        emit('room-closed', msg)
        return
      }
      if (msg.type === 'error') {
        // Terminal server rejection (ticket invalid, bad-password, room-not-found, netplay-disabled, etc.)
        stopTerminal()
      }
      emit(msg.type, msg)
    }
    socket.onclose = (evt) => {
      detachSocketHandlers(socket)
      if (ws !== socket || closedByUs) {
        if (ws === socket) {
          ws = null
          connected.value = false
        }
        return
      }
      connected.value = false
      ws = null
      const closeCode = evt?.code
      const reason = evt?.reason || ''

      if (closeCode === WS_CLOSE_CODES.SUPERSEDED) {
        stopTerminal()
        emit('superseded', { code: closeCode, reason: reason || 'superseded' })
        return
      }
      if (closeCode === WS_CLOSE_CODES.INVALID_TICKET) {
        stopTerminal()
        emit('ticket-invalid', { code: closeCode, reason: reason || 'invalid-ticket' })
        return
      }
      if (closeCode === WS_CLOSE_CODES.FORBIDDEN) {
        stopTerminal()
        emit('forbidden', { code: closeCode, reason: reason || 'forbidden' })
        return
      }
      if (closeCode === WS_CLOSE_CODES.ROOM_CLOSED) {
        stopTerminal()
        if (!roomClosedEmitted) {
          roomClosedEmitted = true
          emit('room-closed', { code: closeCode, reason: reason || 'room-closed' })
        }
        return
      }
      if (closeCode === WS_CLOSE_CODES.ROOM_FULL) {
        stopTerminal()
        emit('room-full', { code: closeCode, reason: reason || 'room-full' })
        return
      }
      if (closeCode === WS_CLOSE_CODES.ACCOUNT_DISABLED) {
        stopTerminal()
        emit('account-disabled', { code: closeCode, reason: reason || 'account-disabled' })
        return
      }
      if (closeCode === WS_CLOSE_CODES.RATE_LIMITED) {
        emit('rate-limited', { code: closeCode, reason: reason || 'rate-limited' })
        emit('closed', { code: closeCode, reason })
        scheduleReconnect(Math.min(reconnectMaxMs, Math.max(reconnectBaseMs * 2, 3_000)))
        return
      }
      if (closeCode === WS_CLOSE_CODES.SLOW_CLIENT) {
        emit('slow-client', { code: closeCode, reason: reason || 'slow-client' })
        emit('closed', { code: closeCode, reason })
        scheduleReconnect()
        return
      }

      emit('closed', { code: closeCode, reason })
      if (!closedByUs) {
        scheduleReconnect()
      }
    }
    socket.onerror = () => {
      // Error path ultimately triggers onclose; intentionally no duplicate retry here.
    }
  }

  function close({ sendLeave: shouldSendLeave = false } = {}) {
    if (shouldSendLeave && ws && ws.readyState === WebSocket.OPEN) {
      sendLeave()
    }
    closedByUs = true
    detachVisibilityWakeup()
    clearReconnectTimer()
    if (ws) {
      const socket = ws
      ws = null
      detachSocketHandlers(socket)
      try { socket.close() } catch {}
    }
    connected.value = false
  }

  function sendChat(text) {
    if (!text) return
    const trimmed = String(text).trim()
    if (!trimmed) return
    send({ type: 'chat', text: trimmed.slice(0, 500) })
  }
  function sendOffer(toPeerId, sdp, negotiationId = null) {
    return send({ type: 'offer', to: toPeerId, sdp, ...(negotiationId ? { negotiationId } : {}) })
  }
  function sendAnswer(toPeerId, sdp, negotiationId = null) {
    return send({ type: 'answer', to: toPeerId, sdp, ...(negotiationId ? { negotiationId } : {}) })
  }
  function sendIce(toPeerId, candidate, negotiationId = null) {
    return send({ type: 'ice', to: toPeerId, candidate, ...(negotiationId ? { negotiationId } : {}) })
  }
  function assignP2(peerId = null) {
    return send({ type: 'assign-p2', peerId: peerId ?? null })
  }
  function claimP2() {
    return send({ type: 'claim-p2' })
  }
  function releaseP2() {
    return send({ type: 'release-p2' })
  }

  return {
    connected,
    on,
    connect,
    close,
    setTicket,
    send,
    sendLeave,
    sendChat,
    sendOffer,
    sendAnswer,
    sendIce,
    assignP2,
    claimP2,
    releaseP2,
  }
}
