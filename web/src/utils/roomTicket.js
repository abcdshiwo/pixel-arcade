import {
  getSessionStorage,
  safeGetItem,
  safeGetJson,
  safeRemoveItem,
  safeSetItem,
  safeSetJson,
} from './safeStorage.js'

/**
 * 房间会话凭证（ticket / pw / reserve / join-cache）在 sessionStorage 中的统一读写与清理。
 * 票据与密码键保持纯字符串值以兼容既有消费者与测试，过期时间单独记录在 `room:meta:exp`。
 */

export const ROOM_TICKET_TTL_MS = 12 * 60 * 60 * 1000
export const ROOM_PASSWORD_TTL_MS = 12 * 60 * 60 * 1000
export const ROOM_RESERVE_TTL_MS = 30 * 1000
export const ROOM_JOIN_CACHE_TTL_MS = 60 * 1000

const EXPIRY_MAP_KEY = 'room:meta:exp'
const ROOM_KEY_PREFIX = 'room:'

export function normalizeRoomCode(code) {
  return String(code || '').trim().toUpperCase()
}

export function roomTicketStorageKey(code) {
  return `room:${normalizeRoomCode(code)}:ticket`
}

export function roomPasswordStorageKey(code) {
  return `room:${normalizeRoomCode(code)}:pw`
}

export function roomReserveStorageKey(code) {
  return `room:${normalizeRoomCode(code)}:reserve`
}

export function roomJoinCacheStorageKey(code) {
  return `room:${normalizeRoomCode(code)}:join-cache`
}

function readExpiryMap() {
  const map = safeGetJson('session', EXPIRY_MAP_KEY, null)
  return map && typeof map === 'object' && !Array.isArray(map) ? map : {}
}

function writeExpiryMap(map) {
  const keys = Object.keys(map)
  if (keys.length === 0) {
    safeRemoveItem('session', EXPIRY_MAP_KEY)
    return
  }
  safeSetJson('session', EXPIRY_MAP_KEY, map)
}

function setKeyExpiry(key, ttlMs) {
  const map = readExpiryMap()
  map[key] = Date.now() + ttlMs
  writeExpiryMap(map)
}

function clearKeyExpiry(key) {
  const map = readExpiryMap()
  if (!(key in map)) return
  delete map[key]
  writeExpiryMap(map)
}

function isKeyExpired(key) {
  const map = readExpiryMap()
  const exp = Number(map[key] || 0)
  if (!exp) return false
  if (Date.now() > exp) {
    delete map[key]
    writeExpiryMap(map)
    return true
  }
  return false
}

function readStringWithExpiry(key, jsonField = null) {
  if (isKeyExpired(key)) {
    safeRemoveItem('session', key)
    return ''
  }
  const raw = safeGetItem('session', key, '')
  if (!raw) return ''
  if (jsonField && raw.trim().startsWith('{')) {
    try {
      const parsed = JSON.parse(raw)
      const expiresAt = Number(parsed?.expiresAt || 0)
      if (expiresAt && Date.now() > expiresAt) {
        safeRemoveItem('session', key)
        clearKeyExpiry(key)
        return ''
      }
      return typeof parsed?.[jsonField] === 'string' ? parsed[jsonField].trim() : ''
    } catch {
      return ''
    }
  }
  return raw
}

export function readRoomTicket(code) {
  const normalized = normalizeRoomCode(code)
  if (!normalized) return ''
  return readStringWithExpiry(roomTicketStorageKey(normalized), 'ticket').trim()
}

export function writeRoomTicket(code, ticket, ttlMs = ROOM_TICKET_TTL_MS) {
  const normalized = normalizeRoomCode(code)
  const clean = typeof ticket === 'string' ? ticket.trim() : ''
  if (!normalized || !clean) return false
  const key = roomTicketStorageKey(normalized)
  const ok = safeSetItem('session', key, clean)
  if (ok) setKeyExpiry(key, ttlMs)
  return ok
}

export function clearRoomTicket(code) {
  const normalized = normalizeRoomCode(code)
  if (!normalized) return false
  const key = roomTicketStorageKey(normalized)
  clearKeyExpiry(key)
  return safeRemoveItem('session', key)
}

export function readRoomPassword(code) {
  const normalized = normalizeRoomCode(code)
  if (!normalized) return ''
  return readStringWithExpiry(roomPasswordStorageKey(normalized))
}

export function writeRoomPassword(code, pw, ttlMs = ROOM_PASSWORD_TTL_MS) {
  const normalized = normalizeRoomCode(code)
  if (!normalized || !pw) return false
  const key = roomPasswordStorageKey(normalized)
  const ok = safeSetItem('session', key, String(pw))
  if (ok) setKeyExpiry(key, ttlMs)
  return ok
}

export function clearRoomPassword(code) {
  const normalized = normalizeRoomCode(code)
  if (!normalized) return false
  const key = roomPasswordStorageKey(normalized)
  clearKeyExpiry(key)
  return safeRemoveItem('session', key)
}

export function readRoomReserveToken(code) {
  const normalized = normalizeRoomCode(code)
  if (!normalized) return ''
  return readStringWithExpiry(roomReserveStorageKey(normalized), 'token').trim()
}

export function writeRoomReserveToken(code, token, ttlMs = ROOM_RESERVE_TTL_MS) {
  const normalized = normalizeRoomCode(code)
  const clean = typeof token === 'string' ? token.trim() : ''
  if (!normalized || !clean) return false
  const key = roomReserveStorageKey(normalized)
  const ok = safeSetItem('session', key, clean)
  if (ok) setKeyExpiry(key, ttlMs)
  return ok
}

export function clearRoomReserveToken(code) {
  const normalized = normalizeRoomCode(code)
  if (!normalized) return false
  const key = roomReserveStorageKey(normalized)
  clearKeyExpiry(key)
  return safeRemoveItem('session', key)
}

export function consumeRoomReserveToken(code) {
  const token = readRoomReserveToken(code)
  if (token) clearRoomReserveToken(code)
  return token
}

export function readRoomJoinCache(code) {
  const normalized = normalizeRoomCode(code)
  if (!normalized) return null
  const key = roomJoinCacheStorageKey(normalized)
  const cached = safeGetJson('session', key, null)
  if (!cached || typeof cached !== 'object') return null
  const savedAt = Number(cached.savedAt || 0)
  if (!savedAt || Date.now() - savedAt > ROOM_JOIN_CACHE_TTL_MS) {
    safeRemoveItem('session', key)
    return null
  }
  return cached
}

export function writeRoomJoinCache(code, { room, ticket = '' } = {}) {
  const normalized = normalizeRoomCode(code)
  if (!normalized || !room || typeof room !== 'object') return false
  return safeSetJson('session', roomJoinCacheStorageKey(normalized), {
    room,
    ticket: typeof ticket === 'string' ? ticket.trim() : '',
    savedAt: Date.now(),
  })
}

export function clearRoomJoinCache(code) {
  const normalized = normalizeRoomCode(code)
  if (!normalized) return false
  return safeRemoveItem('session', roomJoinCacheStorageKey(normalized))
}

export function consumeRoomJoinCache(code) {
  const cached = readRoomJoinCache(code)
  if (cached) clearRoomJoinCache(code)
  return cached
}

export function persistRoomJoinHandoff(code, { room = null, ticket = '', pw = '', reserveToken = '' } = {}) {
  const normalized = normalizeRoomCode(code)
  if (!normalized) return false
  const cleanTicket = typeof ticket === 'string' ? ticket.trim() : ''
  const cleanReserve = typeof reserveToken === 'string' ? reserveToken.trim() : ''
  if (cleanTicket) writeRoomTicket(normalized, cleanTicket)
  if (pw) writeRoomPassword(normalized, pw)
  if (cleanReserve) writeRoomReserveToken(normalized, cleanReserve)
  if (room && typeof room === 'object' && cleanTicket) {
    writeRoomJoinCache(normalized, { room, ticket: cleanTicket })
  }
  return Boolean(cleanTicket || pw || cleanReserve || room)
}

export function clearRoomSessionData(code) {
  const normalized = normalizeRoomCode(code)
  if (!normalized) return
  clearRoomTicket(normalized)
  clearRoomPassword(normalized)
  clearRoomReserveToken(normalized)
  clearRoomJoinCache(normalized)
}

export function clearAllRoomSessionData() {
  const store = getSessionStorage()
  if (!store) return
  try {
    const keysToRemove = []
    for (let i = 0; i < store.length; i += 1) {
      const k = store.key(i)
      if (typeof k === 'string' && k.startsWith(ROOM_KEY_PREFIX)) {
        keysToRemove.push(k)
      }
    }
    for (const k of keysToRemove) {
      safeRemoveItem('session', k)
    }
  } catch {}
}

export function pruneExpiredRoomSessionData() {
  const map = readExpiryMap()
  const now = Date.now()
  let changed = false
  for (const [key, exp] of Object.entries(map)) {
    if (!Number(exp) || now > Number(exp)) {
      safeRemoveItem('session', key)
      delete map[key]
      changed = true
    }
  }
  if (changed) writeExpiryMap(map)
}
