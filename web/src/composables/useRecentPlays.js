import { ref, computed, watch } from 'vue'
import { useAuth } from './useAuth.js'
import { safeGetItem, safeSetItem } from '../utils/safeStorage.js'

export const MAX_RECENT_PLAYS = 24

function storageKey(userId) {
  return `recent-plays:${userId || 'guest'}`
}

export function normalizeRecentEntries(raw) {
  if (!Array.isArray(raw)) return []
  const bestByRom = new Map()
  for (const entry of raw) {
    if (!entry || typeof entry !== 'object') continue
    const romId = Number(entry.romId)
    const playedAt = Number(entry.playedAt)
    if (!Number.isInteger(romId) || romId <= 0) continue
    if (!Number.isFinite(playedAt) || playedAt <= 0) continue
    const prev = bestByRom.get(romId)
    if (!prev || playedAt > prev.playedAt) {
      bestByRom.set(romId, { romId, playedAt })
    }
  }
  return [...bestByRom.values()]
    .sort((a, b) => b.playedAt - a.playedAt)
    .slice(0, MAX_RECENT_PLAYS)
}

export function upsertRecentEntry(entries, romId, playedAt = Date.now()) {
  const id = Number(romId)
  if (!Number.isInteger(id) || id <= 0) return normalizeRecentEntries(entries)
  const ts = Number.isFinite(playedAt) && playedAt > 0 ? playedAt : Date.now()
  return normalizeRecentEntries([
    { romId: id, playedAt: ts },
    ...(Array.isArray(entries) ? entries.filter((e) => Number(e?.romId) !== id) : []),
  ])
}

const memoryStore = new Map()

function readStored(userId) {
  const key = storageKey(userId)
  const raw = safeGetItem('local', key, null)
  if (raw !== null) {
    try {
      return normalizeRecentEntries(JSON.parse(raw))
    } catch {
      return []
    }
  }
  return normalizeRecentEntries(memoryStore.get(key) || [])
}

function writeStored(userId, entries) {
  const key = storageKey(userId)
  memoryStore.set(key, entries)
  safeSetItem('local', key, JSON.stringify(entries))
}

export function useRecentPlays() {
  const auth = useAuth()
  const activeUserId = computed(() => auth?.user?.value?.id || 'guest')
  const recentEntries = ref(readStored(activeUserId.value))

  watch(
    activeUserId,
    (uid) => {
      recentEntries.value = readStored(uid)
    },
    { flush: 'sync' },
  )

  function refreshRecentPlays() {
    recentEntries.value = readStored(activeUserId.value)
  }

  function recordRecentPlay(romId, playedAt = Date.now()) {
    const next = upsertRecentEntry(recentEntries.value, romId, playedAt)
    recentEntries.value = next
    writeStored(activeUserId.value, next)
  }

  function removeRecentIds(ids) {
    const removeSet = new Set(
      (Array.isArray(ids) ? ids : [])
        .map((id) => Number(id))
        .filter((id) => Number.isInteger(id) && id > 0),
    )
    if (!removeSet.size) return
    const next = recentEntries.value.filter((entry) => !removeSet.has(entry.romId))
    if (next.length === recentEntries.value.length) return
    recentEntries.value = next
    writeStored(activeUserId.value, next)
  }

  function clearRecentPlays() {
    recentEntries.value = []
    writeStored(activeUserId.value, [])
  }

  const recentIds = computed(() => recentEntries.value.map((e) => e.romId))

  return {
    recentEntries,
    recentIds,
    refreshRecentPlays,
    recordRecentPlay,
    removeRecentIds,
    clearRecentPlays,
  }
}
