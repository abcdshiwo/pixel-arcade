import { ref, computed, watch, onBeforeUnmount } from 'vue'
import { api } from '../api/client.js'
import { getIndexedDB, getLocalStorage } from '../utils/safeStorage.js'
import { fmtSize } from '../utils/format.js'

export const SRAM_SLOT = -1
export const STATE_SLOTS = Object.freeze([0, 1, 2, 3, 4, 5])
export const DEFAULT_MAX_STATE_BYTES = 16 * 1024 * 1024
export const MAX_THUMBNAIL_BYTES = 2 * 1024 * 1024
export const KEEPALIVE_MAX_BYTES = 60 * 1024

const IDB_NAME = 'arcade-saves-v1'
const IDB_STORE = 'records'
const LEGACY_ACTIVE_SLOT_KEY = 'player:activeManualSlot'
const LEGACY_AUTO_SAVE_KEY = 'player:autoSaveOnExit'
const LEGACY_MIGRATED_BASELINE_MS = 1_000
const PNG_SIGNATURE = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]

export function slotLabel(slot) {
  if (slot === SRAM_SLOT) return '游戏内存档'
  return slot === 0 ? '自动存档' : `槽位 ${slot}`
}

export function normalizeUserId(userId) {
  if (userId === null || userId === undefined || userId === '') return 'guest'
  return String(userId)
}

function toTimestampMs(value) {
  if (value == null) return 0
  if (value instanceof Date) return value.getTime()
  if (typeof value === 'number') {
    return value < 1e11 ? value * 1000 : value
  }
  const parsed = Date.parse(String(value))
  return Number.isNaN(parsed) ? 0 : parsed
}

function bytesEqual(a, b) {
  if (!a || !b || a.byteLength !== b.byteLength) return false
  for (let i = 0; i < a.byteLength; i++) {
    if (a[i] !== b[i]) return false
  }
  return true
}

function readUint32BE(bytes, offset) {
  return (
    ((bytes[offset] << 24) >>> 0) +
    ((bytes[offset + 1] << 16) >>> 0) +
    ((bytes[offset + 2] << 8) >>> 0) +
    (bytes[offset + 3] >>> 0)
  )
}

export function isValidPngBytes(bytes) {
  if (!bytes || bytes.byteLength < 33 || bytes.byteLength > MAX_THUMBNAIL_BYTES) return false
  for (let i = 0; i < PNG_SIGNATURE.length; i++) {
    if (bytes[i] !== PNG_SIGNATURE[i]) return false
  }
  const ihdrLen = readUint32BE(bytes, 8)
  if (ihdrLen !== 13) return false
  if (
    bytes[12] !== 0x49 || // I
    bytes[13] !== 0x48 || // H
    bytes[14] !== 0x44 || // D
    bytes[15] !== 0x52 // R
  ) {
    return false
  }
  const width = readUint32BE(bytes, 16)
  const height = readUint32BE(bytes, 20)
  if (width === 0 || width > 8192 || height === 0 || height > 8192) return false
  // Verify trailing IEND chunk marker (00 00 00 00 'I' 'E' 'N' 'D' <4-byte crc>)
  const end = bytes.byteLength
  if (
    bytes[end - 8] !== 0x49 ||
    bytes[end - 7] !== 0x45 ||
    bytes[end - 6] !== 0x4e ||
    bytes[end - 5] !== 0x44
  ) {
    return false
  }
  return true
}

function startsWithAscii(bytes, text) {
  if (!bytes || bytes.byteLength < text.length) return false
  for (let i = 0; i < text.length; i++) {
    if (bytes[i] !== text.charCodeAt(i)) return false
  }
  return true
}

function isMostlyPrintableText(bytes) {
  const sampleLen = Math.min(bytes.byteLength, 256)
  if (sampleLen === 0) return false
  let printable = 0
  for (let i = 0; i < sampleLen; i++) {
    const b = bytes[i]
    if (b === 0) return false
    if (b === 9 || b === 10 || b === 13 || (b >= 32 && b <= 126)) {
      printable += 1
    }
  }
  return printable / sampleLen > 0.92
}

/**
 * 校验导入的存档字节流。
 * strict=true 时拒绝过小、明显为文本/图片/网页/JSON 等非存档文件。
 */
export function validateStateBytes(bytes, maxBytes = DEFAULT_MAX_STATE_BYTES, { strict = true } = {}) {
  if (!bytes || !bytes.byteLength) {
    return { valid: false, message: '导入的存档文件为空' }
  }
  if (bytes.byteLength > maxBytes) {
    return {
      valid: false,
      message: `存档文件超过 ${fmtSize(maxBytes)} 上限，无法上传至云端`,
    }
  }
  if (!strict) {
    return { valid: true }
  }

  // Known non-save formats
  if (bytes.byteLength >= 8) {
    let isPng = true
    for (let i = 0; i < 8; i++) {
      if (bytes[i] !== PNG_SIGNATURE[i]) {
        isPng = false
        break
      }
    }
    if (isPng) return { valid: false, message: '这是图片文件（PNG），不是游戏存档' }
  }
  if (bytes.byteLength >= 3 && bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff) {
    return { valid: false, message: '这是图片文件（JPEG），不是游戏存档' }
  }
  if (startsWithAscii(bytes, 'GIF8')) {
    return { valid: false, message: '这是图片文件（GIF），不是游戏存档' }
  }
  if (startsWithAscii(bytes, '%PDF')) {
    return { valid: false, message: '这是 PDF 文档，不是游戏存档' }
  }
  if (startsWithAscii(bytes, '<!DOCTYPE') || startsWithAscii(bytes, '<!doctype') || startsWithAscii(bytes, '<html')) {
    return { valid: false, message: '这是网页文件，不是游戏存档' }
  }

  // RetroArch RZIP compressed state header
  if (startsWithAscii(bytes, '#RZIPv')) {
    if (bytes.byteLength < 20) {
      return { valid: false, message: '存档文件头不完整，可能已损坏' }
    }
    return { valid: true }
  }

  // RetroArch uncompressed RASTATE header
  if (startsWithAscii(bytes, 'RASTATE')) {
    if (bytes.byteLength < 16) {
      return { valid: false, message: '存档文件头不完整，可能已损坏' }
    }
    return { valid: true }
  }

  if (bytes.byteLength < 32) {
    return { valid: false, message: '文件过小，不是有效的游戏存档' }
  }

  if (isMostlyPrintableText(bytes)) {
    return { valid: false, message: '文件内容为纯文本，不是有效的游戏存档（.state）' }
  }

  return { valid: true }
}

async function toUint8Array(input) {
  if (!input) return null
  if (input instanceof Uint8Array) return input
  if (input instanceof ArrayBuffer) return new Uint8Array(input)
  if (ArrayBuffer.isView(input)) {
    return new Uint8Array(input.buffer, input.byteOffset, input.byteLength)
  }
  if (typeof input.arrayBuffer === 'function') {
    return new Uint8Array(await input.arrayBuffer())
  }
  return null
}

function isQuotaError(err) {
  if (!err) return false
  const name = String(err.name || '')
  const code = Number(err.code || 0)
  return (
    name === 'QuotaExceededError' ||
    name === 'NS_ERROR_DOM_QUOTA_REACHED' ||
    code === 22 ||
    code === 1014
  )
}

function isNetworkOrTransientError(err) {
  if (!err) return false
  const status = Number(err.status || 0)
  const code = String(err.code || '')
  if (status === 0 || code === 'network_error' || code === 'timeout') return true
  if (status === 429 || status >= 500) return true
  return false
}

function isConflictError(err) {
  if (!err) return false
  return err.status === 409 && (err.code === 'save_conflict' || err.data?.code === 'save_conflict')
}

function isHardClientRejectError(err) {
  if (!err) return false
  const status = Number(err.status || 0)
  return status === 400 || status === 403 || status === 413
}

function createLocalRecordStore(getIdbFactory) {
  const memoryFallback = new Map()
  let dbPromise = null

  function openDb() {
    const idbFactory = getIdbFactory()
    if (!idbFactory || typeof idbFactory.open !== 'function') return Promise.resolve(null)
    if (dbPromise) return dbPromise
    dbPromise = new Promise((resolve) => {
      try {
        const req = idbFactory.open(IDB_NAME, 1)
        req.onupgradeneeded = () => {
          const db = req.result
          if (!db.objectStoreNames.contains(IDB_STORE)) {
            db.createObjectStore(IDB_STORE, { keyPath: 'key' })
          }
        }
        req.onsuccess = () => {
          const db = req.result
          db.onversionchange = () => {
            try { db.close?.() } catch {}
            dbPromise = null
          }
          resolve(db)
        }
        req.onerror = () => {
          dbPromise = null
          resolve(null)
        }
        req.onblocked = () => {
          dbPromise = null
          resolve(null)
        }
      } catch {
        dbPromise = null
        resolve(null)
      }
    })
    return dbPromise
  }

  return {
    async get(key) {
      const mem = memoryFallback.get(key) || null
      if (mem?.memoryOnly) return mem
      const db = await openDb()
      if (!db) return mem
      return new Promise((resolve) => {
        try {
          const tx = db.transaction(IDB_STORE, 'readonly')
          const req = tx.objectStore(IDB_STORE).get(key)
          req.onsuccess = () => resolve(req.result || mem || null)
          req.onerror = () => resolve(mem || null)
        } catch {
          resolve(mem || null)
        }
      })
    },
    async put(record) {
      const db = await openDb()
      if (!db) {
        const memRecord = { ...record, memoryOnly: true }
        memoryFallback.set(record.key, memRecord)
        return { persisted: false, memoryOnly: true, error: null }
      }
      return new Promise((resolve) => {
        try {
          const tx = db.transaction(IDB_STORE, 'readwrite')
          const storeRecord = { ...record }
          delete storeRecord.memoryOnly
          tx.objectStore(IDB_STORE).put(storeRecord)
          tx.oncomplete = () => {
            memoryFallback.delete(record.key)
            resolve({ persisted: true, memoryOnly: false, error: null })
          }
          const handleFailure = (event) => {
            const err = tx.error || event?.target?.error || new Error('本地存储写入失败')
            const memRecord = { ...record, memoryOnly: true }
            memoryFallback.set(record.key, memRecord)
            resolve({
              persisted: false,
              memoryOnly: true,
              quotaExceeded: isQuotaError(err),
              error: err,
            })
          }
          tx.onerror = handleFailure
          tx.onabort = handleFailure
        } catch (err) {
          const memRecord = { ...record, memoryOnly: true }
          memoryFallback.set(record.key, memRecord)
          resolve({
            persisted: false,
            memoryOnly: true,
            quotaExceeded: isQuotaError(err),
            error: err,
          })
        }
      })
    },
    async remove(key) {
      memoryFallback.delete(key)
      const db = await openDb()
      if (!db) return
      await new Promise((resolve) => {
        try {
          const tx = db.transaction(IDB_STORE, 'readwrite')
          tx.objectStore(IDB_STORE).delete(key)
          tx.oncomplete = () => resolve()
          tx.onerror = () => resolve()
          tx.onabort = () => resolve()
        } catch {
          resolve()
        }
      })
    },
  }
}

export function buildUnscopedPrefix(identity) {
  if (
    !identity?.buildId ||
    !identity?.coreArtifactFingerprint ||
    !identity?.contentManifestSha256
  ) {
    return null
  }
  return `${identity.buildId}:${identity.coreArtifactFingerprint}:${identity.contentManifestSha256}`
}

export function buildKeyPrefix(identity) {
  const base = buildUnscopedPrefix(identity)
  if (!base) return null
  return `${normalizeUserId(identity.userId)}:${base}`
}

function legacyLocalStorageKey(identity) {
  const base = buildUnscopedPrefix(identity)
  return base ? `state:${base}` : null
}

function decodeBase64ToBytes(raw) {
  if (!raw || typeof raw !== 'string') return null
  try {
    if (typeof atob === 'function') {
      const bin = atob(raw)
      const out = new Uint8Array(bin.length)
      for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i)
      return out
    }
    return new Uint8Array(Buffer.from(raw, 'base64'))
  } catch {
    return null
  }
}

function emptySlotViews() {
  return STATE_SLOTS.map((slot) => ({
    slot,
    label: slotLabel(slot),
    isAuto: slot === 0,
    exists: false,
    size: null,
    updatedAt: null,
    source: null,
    revision: null,
    pendingSync: false,
    pendingDelete: false,
    hasConflict: false,
    conflict: null,
    memoryOnly: false,
    syncRejectedReason: null,
    hasThumbnail: false,
    thumbnailUrl: null,
  }))
}

function isCloudActive(cloud) {
  return Boolean(cloud && !cloud.deletedAt && (cloud.exists !== false))
}

function isCloudTombstone(cloud) {
  return Boolean(cloud && cloud.deletedAt)
}

function hasServerRevision(cloud) {
  return Boolean(cloud && typeof cloud.revision === 'number' && Number.isFinite(cloud.revision))
}

export function createSaveSlotsManager({
  getIdentity,
  isAuthenticated,
  getMaxStateBytes,
  apiClient = api,
  storage,
  idbFactory,
} = {}) {
  const resolveStorage = () => (storage !== undefined ? storage : getLocalStorage())
  const resolveIdb = () => (idbFactory !== undefined ? idbFactory : getIndexedDB())
  const resolveMaxStateBytes = () => {
    const val = Number(getMaxStateBytes?.())
    return Number.isFinite(val) && val > 0 ? Math.floor(val) : DEFAULT_MAX_STATE_BYTES
  }

  const localStore = createLocalRecordStore(resolveIdb)
  const slots = ref(emptySlotViews())
  const sramInfo = ref({
    exists: false,
    size: null,
    updatedAt: null,
    source: null,
    revision: null,
    pendingSync: false,
    memoryOnly: false,
    hasConflict: false,
  })
  const loading = ref(false)
  const loadError = ref(null)
  const conflicts = ref({})
  const syncingPending = ref(false)
  const sramGuard = ref({ active: false, slot: null, at: 0, dirtyBytes: null })
  const otherVersionSaves = ref([])
  const otherSavesLoading = ref(false)
  const otherSavesError = ref(null)

  let primedPrefix = null
  let lastLocalSramPrefix = null
  let lastLocalSramBytes = null
  let lastCloudSramPrefix = null
  let lastCloudSramBytes = null
  let stateEpoch = 0
  let resetEpoch = 0
  let syncPendingPromise = null

  const activeObjectUrls = new Set()
  const knownCloudRevisions = new Map()
  const slotEpochs = new Map()
  const slotQueues = new Map()

  function getSlotEpoch(key) {
    return slotEpochs.get(key) || 0
  }

  function bumpSlotEpoch(key) {
    const next = getSlotEpoch(key) + 1
    slotEpochs.set(key, next)
    return next
  }

  function runSlotSerial(key, task) {
    const prev = slotQueues.get(key) || Promise.resolve()
    const run = prev.then(task, task)
    const guarded = run.catch(() => {}).finally(() => {
      if (slotQueues.get(key) === guarded) {
        slotQueues.delete(key)
      }
    })
    slotQueues.set(key, guarded)
    return run
  }

  function currentUserId() {
    return normalizeUserId(getIdentity?.()?.userId)
  }

  function activeSlotStorageKey() {
    return `player:${currentUserId()}:activeManualSlot`
  }

  function autoSaveStorageKey() {
    return `player:${currentUserId()}:autoSaveOnExit`
  }

  function readStoredSlot() {
    const store = resolveStorage()
    try {
      const scoped = store?.getItem?.(activeSlotStorageKey())
      const raw = scoped ?? (currentUserId() === 'guest' ? store?.getItem?.(LEGACY_ACTIVE_SLOT_KEY) : null)
      const parsed = Number(raw)
      if (Number.isInteger(parsed) && parsed >= 1 && parsed <= 5) return parsed
    } catch {}
    return 1
  }

  function readStoredAutoSave() {
    const store = resolveStorage()
    try {
      const scoped = store?.getItem?.(autoSaveStorageKey())
      const raw = scoped ?? (currentUserId() === 'guest' ? store?.getItem?.(LEGACY_AUTO_SAVE_KEY) : null)
      if (raw === '0' || raw === 'false') return false
    } catch {}
    return true
  }

  const activeManualSlot = ref(readStoredSlot())
  const autoSaveOnExit = ref(readStoredAutoSave())

  const pendingCount = computed(() => {
    const slotPending = slots.value.filter((s) => s.pendingSync || s.pendingDelete).length
    const sramPending = sramInfo.value.pendingSync ? 1 : 0
    return slotPending + sramPending
  })

  const conflictList = computed(() => Object.values(conflicts.value))

  function setActiveManualSlot(slot) {
    if (!Number.isInteger(slot) || slot < 1 || slot > 5) return
    activeManualSlot.value = slot
    try { resolveStorage()?.setItem?.(activeSlotStorageKey(), String(slot)) } catch {}
  }

  function setAutoSaveOnExit(enabled) {
    const val = Boolean(enabled)
    autoSaveOnExit.value = val
    try { resolveStorage()?.setItem?.(autoSaveStorageKey(), val ? '1' : '0') } catch {}
  }

  function setConflict(slot, entry) {
    if (!entry) {
      if (slot in conflicts.value) {
        const next = { ...conflicts.value }
        delete next[slot]
        conflicts.value = next
      }
      return
    }
    conflicts.value = { ...conflicts.value, [slot]: entry }
  }

  function clearConflict(slot) {
    setConflict(slot, null)
  }

  function revokeObjectUrls() {
    for (const url of activeObjectUrls) {
      try { URL.revokeObjectURL?.(url) } catch {}
    }
    activeObjectUrls.clear()
  }

  function makeLocalThumbUrl(thumbBytes) {
    if (!thumbBytes || !thumbBytes.byteLength) return null
    try {
      if (typeof URL?.createObjectURL === 'function') {
        const url = URL.createObjectURL(new Blob([thumbBytes], { type: 'image/png' }))
        activeObjectUrls.add(url)
        return url
      }
    } catch {}
    if (typeof Buffer !== 'undefined') {
      return `data:image/png;base64,${Buffer.from(thumbBytes).toString('base64')}`
    }
    return null
  }

  function safeStorageGet(key) {
    try {
      return resolveStorage()?.getItem?.(key) ?? null
    } catch {
      return null
    }
  }

  function safeStorageSet(key, val) {
    try {
      resolveStorage()?.setItem?.(key, val)
    } catch {}
  }

  function safeStorageRemove(key) {
    try {
      resolveStorage()?.removeItem?.(key)
    } catch {}
  }

  async function readLocalSlotRecord(identity, slot) {
    const prefix = buildKeyPrefix(identity)
    if (!prefix) return null
    const record = await localStore.get(`${prefix}:${slot}`)
    if (record && (record.bytes?.byteLength || record.pendingDelete)) return record

    // Only auto-migrate legacy unscoped localStorage slot 0 for guest mode.
    // Authenticated accounts MUST go through explicit user confirmation via findLegacyUnscopedSave/importLegacyUnscopedSave
    // so an old shared-browser save can never silently leak into another account.
    if (slot === 0 && normalizeUserId(identity.userId) === 'guest') {
      const legacyKey = legacyLocalStorageKey(identity)
      const raw = legacyKey ? safeStorageGet(legacyKey) : null
      const bytes = decodeBase64ToBytes(raw)
      if (bytes?.byteLength) {
        const migrated = {
          key: `${prefix}:0`,
          slot: 0,
          bytes,
          thumbBytes: null,
          size: bytes.byteLength,
          updatedAt: LEGACY_MIGRATED_BASELINE_MS,
          baseRevision: 0,
          cloudRevision: null,
          pendingSync: false,
          pendingDelete: false,
          deletedAt: null,
        }
        await localStore.put(migrated)
        return migrated
      }
    }
    return null
  }

  async function writeLocalSlotRecord(
    identity,
    slot,
    bytes,
    thumbBytes = null,
    {
      pendingSync = true,
      pendingDelete = false,
      deletedAt = null,
      updatedAt = Date.now(),
      baseRevision = 0,
      cloudRevision = null,
      conflictCloudMeta = null,
      syncRejectedReason = null,
    } = {},
  ) {
    const prefix = buildKeyPrefix(identity)
    if (!prefix) return { record: null, persisted: false, memoryOnly: false, quotaExceeded: false, error: null }
    if (!pendingDelete && !bytes?.byteLength) {
      return { record: null, persisted: false, memoryOnly: false, quotaExceeded: false, error: null }
    }
    const record = {
      key: `${prefix}:${slot}`,
      slot,
      bytes: bytes?.byteLength ? new Uint8Array(bytes) : null,
      thumbBytes: thumbBytes?.byteLength ? new Uint8Array(thumbBytes) : null,
      size: bytes?.byteLength || 0,
      updatedAt,
      baseRevision: Number.isFinite(Number(baseRevision)) ? Number(baseRevision) : 0,
      cloudRevision: Number.isFinite(Number(cloudRevision)) ? Number(cloudRevision) : null,
      pendingSync: Boolean(pendingSync),
      pendingDelete: Boolean(pendingDelete),
      deletedAt,
      conflictCloudMeta,
      syncRejectedReason,
    }
    const writeRes = await localStore.put(record)
    return {
      record: writeRes.persisted ? record : { ...record, memoryOnly: true },
      ...writeRes,
    }
  }

  /**
   * 检测旧版未按用户隔离的本地存档（IDB 无 userId 前缀或旧 localStorage），
   * 返回可提示用户确认导入的列表；不会自动导入或同步。
   */
  async function findLegacyUnscopedSaves(identity = getIdentity?.()) {
    const base = buildUnscopedPrefix(identity)
    if (!base) return []
    const uid = normalizeUserId(identity.userId)
    const found = []

    for (const slot of [...STATE_SLOTS, SRAM_SLOT]) {
      const legacyIdbKey = `${base}:${slot}`
      const decisionKey = `player:${uid}:legacy-reviewed:idb:${legacyIdbKey}`
      if (safeStorageGet(decisionKey)) continue
      const rec = await localStore.get(legacyIdbKey)
      if (rec?.bytes?.byteLength) {
        found.push({
          kind: 'idb',
          legacyKey: legacyIdbKey,
          decisionKey,
          slot,
          size: rec.bytes.byteLength,
          updatedAt: rec.updatedAt || null,
          bytes: new Uint8Array(rec.bytes),
          thumbBytes: rec.thumbBytes?.byteLength ? new Uint8Array(rec.thumbBytes) : null,
        })
      }
    }

    const lsKey = legacyLocalStorageKey(identity)
    if (lsKey && uid !== 'guest') {
      const decisionKey = `player:${uid}:legacy-reviewed:ls:${lsKey}`
      if (!safeStorageGet(decisionKey)) {
        const bytes = decodeBase64ToBytes(safeStorageGet(lsKey))
        if (bytes?.byteLength) {
          found.push({
            kind: 'localStorage',
            legacyKey: lsKey,
            decisionKey,
            slot: 0,
            size: bytes.byteLength,
            updatedAt: LEGACY_MIGRATED_BASELINE_MS,
            bytes,
            thumbBytes: null,
          })
        }
      }
    }

    return found
  }

  async function resolveLegacyUnscopedSave(item, accept) {
    if (!item?.decisionKey) return
    safeStorageSet(item.decisionKey, accept ? 'imported' : 'dismissed')
    if (!accept) return
    const identity = getIdentity?.()
    if (!identity || !buildKeyPrefix(identity)) return
    if (item.slot === SRAM_SLOT) {
      await syncSramIfChanged(item.bytes)
    } else {
      await saveToSlot(item.slot, { state: item.bytes, thumbnail: item.thumbBytes || null })
    }
    if (item.kind === 'idb') {
      await localStore.remove(item.legacyKey)
    } else if (item.kind === 'localStorage') {
      safeStorageRemove(item.legacyKey)
    }
  }

  function detectLocalVsCloudConflict(local, cloud) {
    if (!local) return null
    if (local.pendingDelete) {
      if (!cloud || isCloudTombstone(cloud)) return null
      if (hasServerRevision(cloud) && cloud.revision !== local.baseRevision) {
        return { kind: 'delete', cloudMeta: cloud }
      }
      return null
    }
    if (!local.pendingSync || !local.bytes?.byteLength) return null
    if (local.conflictCloudMeta) {
      return { kind: local.slot === SRAM_SLOT ? 'sram' : 'save', cloudMeta: cloud || local.conflictCloudMeta }
    }
    if (!cloud) return null
    if (hasServerRevision(cloud)) {
      if (cloud.revision !== local.baseRevision) {
        return { kind: local.slot === SRAM_SLOT ? 'sram' : 'save', cloudMeta: cloud }
      }
      return null
    }
    // Fallback for test mocks without revision: detect conflict only if cloud is tombstone or strictly newer
    if (isCloudTombstone(cloud)) {
      return { kind: local.slot === SRAM_SLOT ? 'sram' : 'save', cloudMeta: cloud }
    }
    if (toTimestampMs(cloud.updatedAt) > toTimestampMs(local.updatedAt)) {
      return { kind: local.slot === SRAM_SLOT ? 'sram' : 'save', cloudMeta: cloud }
    }
    return null
  }

  function shouldAutoSyncLocalOverCloud(local, cloud) {
    if (!local || local.syncRejectedReason) return false
    if (local.pendingDelete) {
      if (!cloud || isCloudTombstone(cloud)) return false
      return !hasServerRevision(cloud) || cloud.revision === local.baseRevision
    }
    if (!local.pendingSync || !local.bytes?.byteLength) return false
    if (detectLocalVsCloudConflict(local, cloud)) return false
    return true
  }

  async function refreshSlots({ skipAutoSync = false } = {}) {
    const identity = getIdentity?.()
    const prefix = buildKeyPrefix(identity)
    const callEpoch = ++stateEpoch
    if (!prefix || !identity?.romId) {
      revokeObjectUrls()
      slots.value = emptySlotViews()
      sramInfo.value = {
        exists: false,
        size: null,
        updatedAt: null,
        source: null,
        revision: null,
        pendingSync: false,
        memoryOnly: false,
        hasConflict: false,
      }
      loadError.value = null
      primedPrefix = null
      return slots.value
    }

    loading.value = true
    loadError.value = null
    try {
      const cloudBySlot = new Map()
      let cloudSram = null
      let cloudFetchOk = false
      const authed = Boolean(isAuthenticated?.() && typeof apiClient?.saveSlots === 'function')

      if (authed) {
        try {
          const res = await apiClient.saveSlots(identity.romId, identity.buildId)
          cloudFetchOk = true
          for (const item of res?.slots || []) {
            cloudBySlot.set(item.slot, item)
            if (hasServerRevision(item)) {
              knownCloudRevisions.set(`${prefix}:${item.slot}`, item.revision)
            }
          }
          if (res?.sram) {
            cloudSram = res.sram
            if (hasServerRevision(res.sram)) {
              knownCloudRevisions.set(`${prefix}:${SRAM_SLOT}`, res.sram.revision)
            }
          }
        } catch (err) {
          cloudFetchOk = false
          loadError.value = err?.message || '获取云端存档列表失败，已显示本地缓存'
        }
      }

      const [localRecords, localSram] = await Promise.all([
        Promise.all(STATE_SLOTS.map((slot) => readLocalSlotRecord(identity, slot))),
        readLocalSlotRecord(identity, SRAM_SLOT),
      ])

      if (callEpoch !== stateEpoch || buildKeyPrefix(getIdentity?.()) !== prefix) {
        return slots.value
      }

      // Clean up stale synced local records if cloud confirmed deletion / absence
      if (cloudFetchOk) {
        const cleanups = []
        STATE_SLOTS.forEach((slot, idx) => {
          const local = localRecords[idx]
          const cloud = cloudBySlot.get(slot)
          if (!local) return
          if (local.pendingDelete && (!cloud || isCloudTombstone(cloud))) {
            cleanups.push(localStore.remove(local.key))
            localRecords[idx] = null
          } else if (!local.pendingSync && !local.pendingDelete && (!cloud || isCloudTombstone(cloud))) {
            cleanups.push(localStore.remove(local.key))
            localRecords[idx] = null
          }
        })
        if (localSram) {
          const sramGone = !cloudSram || isCloudTombstone(cloudSram) || !isCloudActive(cloudSram)
          if (localSram.pendingDelete && sramGone) {
            cleanups.push(localStore.remove(localSram.key))
          } else if (!localSram.pendingSync && !localSram.pendingDelete && sramGone) {
            cleanups.push(localStore.remove(localSram.key))
          }
        }
        if (cleanups.length) await Promise.all(cleanups)
      }

      revokeObjectUrls()

      const nextConflicts = { ...conflicts.value }
      let hasEligiblePending = false

      slots.value = STATE_SLOTS.map((slot, idx) => {
        const cloud = cloudBySlot.get(slot)
        const cloudActive = isCloudActive(cloud) ? cloud : null
        const local = localRecords[idx]

        const conflictDetected = cloudFetchOk ? detectLocalVsCloudConflict(local, cloud) : (
          local?.conflictCloudMeta ? { kind: 'save', cloudMeta: local.conflictCloudMeta } : null
        )

        if (conflictDetected) {
          nextConflicts[slot] = {
            slot,
            kind: conflictDetected.kind,
            localRecord: local,
            cloudMeta: conflictDetected.cloudMeta,
            errorMessage: conflictDetected.kind === 'delete'
              ? '云端存档已在其他设备更新，请确认是否继续删除'
              : (isCloudTombstone(conflictDetected.cloudMeta)
                ? '云端存档已在其他设备删除，但本地有未同步的新进度'
                : '云端与本地均修改了此槽位，请选择保留哪一份'),
          }
        } else if (cloudFetchOk && slot in nextConflicts) {
          delete nextConflicts[slot]
        }

        if (cloudFetchOk && shouldAutoSyncLocalOverCloud(local, cloud)) {
          hasEligiblePending = true
        }

        if (local?.pendingDelete) {
          return {
            slot,
            label: slotLabel(slot),
            isAuto: slot === 0,
            exists: Boolean(conflictDetected),
            size: conflictDetected ? (cloudActive?.size ?? local.size) : null,
            updatedAt: conflictDetected ? toTimestampMs(cloudActive?.updatedAt || local.updatedAt) : null,
            source: 'local',
            revision: cloud?.revision ?? local.baseRevision ?? null,
            pendingSync: false,
            pendingDelete: true,
            hasConflict: Boolean(conflictDetected),
            conflict: conflictDetected ? nextConflicts[slot] : null,
            memoryOnly: Boolean(local.memoryOnly),
            syncRejectedReason: null,
            hasThumbnail: false,
            thumbnailUrl: null,
          }
        }

        if (local?.pendingSync && local?.bytes?.byteLength) {
          const thumbUrl = makeLocalThumbUrl(local.thumbBytes)
          return {
            slot,
            label: slotLabel(slot),
            isAuto: slot === 0,
            exists: true,
            size: local.size,
            updatedAt: toTimestampMs(local.updatedAt),
            source: 'local',
            revision: cloudActive?.revision ?? local.baseRevision ?? null,
            pendingSync: true,
            pendingDelete: false,
            hasConflict: Boolean(conflictDetected),
            conflict: conflictDetected ? nextConflicts[slot] : null,
            memoryOnly: Boolean(local.memoryOnly),
            syncRejectedReason: local.syncRejectedReason || null,
            hasThumbnail: Boolean(thumbUrl),
            thumbnailUrl: thumbUrl,
          }
        }

        if (cloudActive) {
          return {
            slot,
            label: slotLabel(slot),
            isAuto: slot === 0,
            exists: true,
            size: cloudActive.size,
            updatedAt: toTimestampMs(cloudActive.updatedAt),
            source: 'cloud',
            revision: cloudActive.revision ?? null,
            pendingSync: false,
            pendingDelete: false,
            hasConflict: false,
            conflict: null,
            memoryOnly: false,
            syncRejectedReason: null,
            hasThumbnail: Boolean(cloudActive.hasThumbnail),
            thumbnailUrl: cloudActive.thumbnailUrl || null,
          }
        }

        if ((!authed || !cloudFetchOk) && local?.bytes?.byteLength) {
          const thumbUrl = makeLocalThumbUrl(local.thumbBytes)
          return {
            slot,
            label: slotLabel(slot),
            isAuto: slot === 0,
            exists: true,
            size: local.size,
            updatedAt: toTimestampMs(local.updatedAt),
            source: 'local',
            revision: null,
            pendingSync: false,
            pendingDelete: false,
            hasConflict: false,
            conflict: null,
            memoryOnly: Boolean(local.memoryOnly),
            syncRejectedReason: null,
            hasThumbnail: Boolean(thumbUrl),
            thumbnailUrl: thumbUrl,
          }
        }

        return {
          slot,
          label: slotLabel(slot),
          isAuto: slot === 0,
          exists: false,
          size: null,
          updatedAt: null,
          source: null,
          revision: cloud?.revision ?? null,
          pendingSync: false,
          pendingDelete: false,
          hasConflict: false,
          conflict: null,
          memoryOnly: false,
          syncRejectedReason: null,
          hasThumbnail: false,
          thumbnailUrl: null,
        }
      })

      const activeCloudSram = isCloudActive(cloudSram) ? cloudSram : null
      const sramStaleAfterDelete = cloudFetchOk && localSram && !localSram.pendingSync && !localSram.pendingDelete && !activeCloudSram
      const effectiveLocalSram = sramStaleAfterDelete ? null : localSram

      const sramConflict = cloudFetchOk ? detectLocalVsCloudConflict(effectiveLocalSram, cloudSram) : (
        effectiveLocalSram?.conflictCloudMeta ? { kind: 'sram', cloudMeta: effectiveLocalSram.conflictCloudMeta } : null
      )
      if (sramConflict) {
        nextConflicts[SRAM_SLOT] = {
          slot: SRAM_SLOT,
          kind: 'sram',
          localRecord: effectiveLocalSram,
          cloudMeta: sramConflict.cloudMeta,
          errorMessage: isCloudTombstone(sramConflict.cloudMeta)
            ? '云端游戏内存档已删除，但本地仍有未同步改动'
            : '云端与本地均更新了游戏内存档，请选择保留哪一份',
        }
      } else if (cloudFetchOk && SRAM_SLOT in nextConflicts) {
        delete nextConflicts[SRAM_SLOT]
      }

      if (cloudFetchOk && !sramGuard.value.active && shouldAutoSyncLocalOverCloud(effectiveLocalSram, cloudSram)) {
        hasEligiblePending = true
      }

      conflicts.value = nextConflicts

      if (effectiveLocalSram?.pendingSync && effectiveLocalSram?.bytes?.byteLength) {
        sramInfo.value = {
          exists: true,
          size: effectiveLocalSram.size,
          updatedAt: toTimestampMs(effectiveLocalSram.updatedAt),
          source: 'local',
          revision: activeCloudSram?.revision ?? effectiveLocalSram.baseRevision ?? null,
          pendingSync: true,
          memoryOnly: Boolean(effectiveLocalSram.memoryOnly),
          hasConflict: Boolean(sramConflict),
        }
      } else if (activeCloudSram) {
        sramInfo.value = {
          exists: true,
          size: activeCloudSram.size,
          updatedAt: toTimestampMs(activeCloudSram.updatedAt),
          source: 'cloud',
          revision: activeCloudSram.revision ?? null,
          pendingSync: false,
          memoryOnly: false,
          hasConflict: false,
        }
      } else if ((!authed || !cloudFetchOk) && effectiveLocalSram?.bytes?.byteLength) {
        sramInfo.value = {
          exists: true,
          size: effectiveLocalSram.size,
          updatedAt: toTimestampMs(effectiveLocalSram.updatedAt),
          source: 'local',
          revision: null,
          pendingSync: false,
          memoryOnly: Boolean(effectiveLocalSram.memoryOnly),
          hasConflict: false,
        }
      } else {
        sramInfo.value = {
          exists: false,
          size: null,
          updatedAt: null,
          source: null,
          revision: cloudSram?.revision ?? null,
          pendingSync: false,
          memoryOnly: false,
          hasConflict: false,
        }
      }

      primedPrefix = prefix

      if (!skipAutoSync && cloudFetchOk && hasEligiblePending && !syncPendingPromise) {
        // Trigger background sync for cleanly mergeable pending records (no conflict)
        queueMicrotask(() => {
          syncPendingSlots({ prefetchedCloud: { cloudBySlot, cloudSram } }).catch(() => {})
        })
      }

      return slots.value
    } finally {
      if (callEpoch === stateEpoch) loading.value = false
    }
  }

  async function uploadStateAtomically(identity, slot, stateBytes, thumbBytes, { baseRevision, force = false } = {}) {
    const stateBlob = new Blob([stateBytes], { type: 'application/octet-stream' })
    const validThumb = thumbBytes?.byteLength && slot >= 0 && isValidPngBytes(thumbBytes)
      ? new Blob([thumbBytes], { type: 'image/png' })
      : null

    if (typeof apiClient?.saveUploadMultipart === 'function' && validThumb) {
      return apiClient.saveUploadMultipart(identity.romId, identity.buildId, {
        state: stateBlob,
        thumbnail: validThumb,
        slot,
        baseRevision,
        force,
      })
    }

    return apiClient.saveUpload(identity.romId, identity.buildId, stateBlob, slot, {
      baseRevision,
      force,
      thumbnail: validThumb || undefined,
      multipart: Boolean(validThumb),
    })
  }

  async function saveToSlot(slot, { state, thumbnail = null, force = false, baseRevision } = {}) {
    if (!STATE_SLOTS.includes(slot)) throw new Error('无效的存档槽位')
    const identity = getIdentity?.()
    const prefix = buildKeyPrefix(identity)
    if (!identity?.romId || !prefix) throw new Error('游戏构建尚未就绪')
    if (!state) throw new Error('存档内容为空')

    if (slot >= 1 && slot <= 5) setActiveManualSlot(slot)

    const key = `${prefix}:${slot}`
    const callResetEpoch = resetEpoch
    const mySlotEpoch = bumpSlotEpoch(key)

    return runSlotSerial(key, async () => {
      const stateBytes = await toUint8Array(state)
      if (!stateBytes?.byteLength) throw new Error('存档内容为空')

      const maxStateBytes = resolveMaxStateBytes()
      const rawThumbBytes = thumbnail ? await toUint8Array(thumbnail) : null
      const thumbBytes = rawThumbBytes?.byteLength && isValidPngBytes(rawThumbBytes) ? rawThumbBytes : null
      const thumbInvalid = Boolean(rawThumbBytes?.byteLength && !thumbBytes)

      const existingLocal = await readLocalSlotRecord(identity, slot)
      const knownRev = knownCloudRevisions.has(key)
        ? knownCloudRevisions.get(key)
        : 0
      const expectedBaseRev = baseRevision !== undefined && baseRevision !== null
        ? Number(baseRevision)
        : (existingLocal?.pendingSync ? existingLocal.baseRevision : knownRev)

      const nowMs = Date.now()
      const localWrite = await writeLocalSlotRecord(identity, slot, stateBytes, thumbBytes, {
        pendingSync: true,
        pendingDelete: false,
        updatedAt: nowMs,
        baseRevision: expectedBaseRev,
        cloudRevision: knownRev,
      })

      let warning = thumbInvalid ? '缩略图格式无效或超过 2MB，已仅保存存档进度' : null
      const authed = Boolean(isAuthenticated?.() && typeof apiClient?.saveUpload === 'function')

      if (stateBytes.byteLength > maxStateBytes) {
        const msg = `存档超过服务端上限（${fmtSize(maxStateBytes)}），仅保存在本地`
        await writeLocalSlotRecord(identity, slot, stateBytes, thumbBytes, {
          pendingSync: false,
          updatedAt: nowMs,
          baseRevision: expectedBaseRev,
          cloudRevision: knownRev,
          syncRejectedReason: msg,
        })
        if (!localWrite.persisted) {
          throw new Error(`存档超过 ${fmtSize(maxStateBytes)} 且浏览器存储空间不足，请立即导出备份`)
        }
        await refreshSlots({ skipAutoSync: true })
        return {
          slot,
          source: 'local',
          rejected: true,
          errorMessage: msg,
          localPersisted: localWrite.persisted,
          memoryOnly: localWrite.memoryOnly,
          warning,
        }
      }

      if (!authed) {
        if (!localWrite.persisted) {
          const err = new Error(
            localWrite.quotaExceeded
              ? '浏览器本地存储空间已满，无法保存存档，请导出 .state 文件备份'
              : '浏览器本地存储不可用，无法保存存档，请导出 .state 文件备份',
          )
          err.code = localWrite.quotaExceeded ? 'local_quota_exceeded' : 'local_storage_error'
          await refreshSlots({ skipAutoSync: true })
          throw err
        }
        await refreshSlots({ skipAutoSync: true })
        return {
          slot,
          source: 'local',
          pendingSync: false,
          localPersisted: true,
          memoryOnly: false,
          warning,
        }
      }

      let result = {
        slot,
        source: 'local',
        pendingSync: true,
        localPersisted: localWrite.persisted,
        memoryOnly: localWrite.memoryOnly,
        warning,
      }

      try {
        const uploaded = await uploadStateAtomically(identity, slot, stateBytes, thumbBytes, {
          baseRevision: expectedBaseRev,
          force,
        })
        const newRev = typeof uploaded?.revision === 'number' ? uploaded.revision : expectedBaseRev + 1
        if (callResetEpoch === resetEpoch) {
          knownCloudRevisions.set(key, newRev)
          clearConflict(slot)
          await writeLocalSlotRecord(identity, slot, stateBytes, thumbBytes, {
            pendingSync: false,
            pendingDelete: false,
            updatedAt: toTimestampMs(uploaded?.updatedAt) || nowMs,
            baseRevision: newRev,
            cloudRevision: newRev,
            conflictCloudMeta: null,
            syncRejectedReason: null,
          })
        }
        if (!localWrite.persisted && !warning) {
          warning = '浏览器本地缓存空间不足，存档已仅保存至云端'
        }
        result = {
          slot,
          source: 'cloud',
          revision: newRev,
          updatedAt: uploaded?.updatedAt || nowMs,
          localPersisted: localWrite.persisted,
          memoryOnly: false,
          warning,
        }
      } catch (err) {
        if (isConflictError(err)) {
          const current = err?.data?.current || null
          if (current?.revision != null && Number.isFinite(Number(current.revision))) {
            knownCloudRevisions.set(key, Number(current.revision))
          }
          const conflictEntry = {
            slot,
            kind: 'save',
            localRecord: (await writeLocalSlotRecord(identity, slot, stateBytes, thumbBytes, {
              pendingSync: true,
              pendingDelete: false,
              updatedAt: nowMs,
              baseRevision: expectedBaseRev,
              cloudRevision: current?.revision ?? knownRev,
              conflictCloudMeta: current,
            })).record,
            cloudMeta: current,
            errorMessage: err.message || '云端已有更新版本，请选择要保留哪一份',
          }
          setConflict(slot, conflictEntry)
          result = {
            slot,
            source: 'conflict',
            conflict: true,
            current,
            error: err,
            errorMessage: conflictEntry.errorMessage,
            localPersisted: localWrite.persisted,
            memoryOnly: localWrite.memoryOnly,
          }
        } else if (isHardClientRejectError(err)) {
          const reason = err.message || `云端拒绝保存 (${err.status})`
          await writeLocalSlotRecord(identity, slot, stateBytes, thumbBytes, {
            pendingSync: false,
            updatedAt: nowMs,
            baseRevision: expectedBaseRev,
            cloudRevision: knownRev,
            syncRejectedReason: reason,
          })
          if (!localWrite.persisted) {
            throw new Error(`${reason}；且浏览器本地空间不足，请导出 .state 备份`)
          }
          result = {
            slot,
            source: 'local',
            rejected: true,
            pendingSync: false,
            error: err,
            errorMessage: `${reason}，仅保存在本地`,
            localPersisted: localWrite.persisted,
            memoryOnly: localWrite.memoryOnly,
          }
        } else {
          // Transient / offline / 401 — keep pendingSync: true for retry when recovered
          if (!localWrite.persisted) {
            const failErr = new Error(
              `${err?.message || '上传失败'}；且浏览器本地存储空间不足，请导出 .state 备份`,
            )
            failErr.code = localWrite.quotaExceeded ? 'local_quota_exceeded' : 'local_storage_error'
            await refreshSlots({ skipAutoSync: true })
            throw failErr
          }
          result = {
            slot,
            source: 'local',
            pendingSync: true,
            error: err,
            errorMessage: err?.message || '云端上传失败，已先保存至本地，联网后将自动补传',
            localPersisted: localWrite.persisted,
            memoryOnly: localWrite.memoryOnly,
            warning,
          }
        }
      }

        if (callResetEpoch === resetEpoch) {
          await refreshSlots({ skipAutoSync: true })
        }
      return result
    })
  }

  async function loadFromSlot(slot) {
    if (!STATE_SLOTS.includes(slot)) throw new Error('无效的存档槽位')
    const identity = getIdentity?.()
    const prefix = buildKeyPrefix(identity)
    if (!identity?.romId || !prefix) return null

    const local = await readLocalSlotRecord(identity, slot)
    if (local?.pendingSync && local?.bytes?.byteLength) {
      if (slot >= 1 && slot <= 5) setActiveManualSlot(slot)
      return {
        blob: new Blob([local.bytes], { type: 'application/octet-stream' }),
        slot,
        source: 'local',
        pendingSync: true,
        memoryOnly: Boolean(local.memoryOnly),
      }
    }

    if (isAuthenticated?.() && typeof apiClient?.saveLoad === 'function') {
      try {
        const cloudBlob = await apiClient.saveLoad(identity.romId, identity.buildId, slot)
        if (cloudBlob && cloudBlob.size > 0) {
          if (slot >= 1 && slot <= 5) setActiveManualSlot(slot)
          return { blob: cloudBlob, slot, source: 'cloud', pendingSync: false, memoryOnly: false }
        }
      } catch {
        // Fall through to local cache when offline
      }
    }

    if (local?.bytes?.byteLength && !local.pendingDelete) {
      if (slot >= 1 && slot <= 5) setActiveManualSlot(slot)
      return {
        blob: new Blob([local.bytes], { type: 'application/octet-stream' }),
        slot,
        source: 'local',
        pendingSync: Boolean(local.pendingSync),
        memoryOnly: Boolean(local.memoryOnly),
      }
    }
    return null
  }

  async function quickLoadLatest() {
    const identity = getIdentity?.()
    const prefix = buildKeyPrefix(identity)
    if (!prefix) return null
    if (primedPrefix !== prefix) await refreshSlots({ skipAutoSync: true })

    const populated = slots.value
      .filter((s) => s.exists && !s.pendingDelete)
      .sort((a, b) => (b.updatedAt || 0) - (a.updatedAt || 0))

    for (const candidate of populated) {
      const loaded = await loadFromSlot(candidate.slot)
      if (loaded) return loaded
    }
    return loadFromSlot(0)
  }

  async function deleteSlot(slot) {
    if (!STATE_SLOTS.includes(slot)) throw new Error('无效的存档槽位')
    const identity = getIdentity?.()
    const prefix = buildKeyPrefix(identity)
    if (!prefix) return { ok: false }

    const key = `${prefix}:${slot}`
    const callResetEpoch = resetEpoch
    const mySlotEpoch = bumpSlotEpoch(key)

    return runSlotSerial(key, async () => {
      const existingLocal = await readLocalSlotRecord(identity, slot)
      const rawKnownRev = knownCloudRevisions.has(key)
        ? knownCloudRevisions.get(key)
        : (existingLocal?.pendingSync ? existingLocal.baseRevision : existingLocal?.cloudRevision)
      const knownRev = Number.isInteger(Number(rawKnownRev)) && rawKnownRev !== null && rawKnownRev !== undefined && Number(rawKnownRev) >= 0
        ? Number(rawKnownRev)
        : 0
      const authed = Boolean(isAuthenticated?.() && typeof apiClient?.saveDelete === 'function')

      if (authed) {
        try {
          const res = await apiClient.saveDelete(identity.romId, identity.buildId, slot, {
            baseRevision: knownRev,
          })
          if (callResetEpoch === resetEpoch) {
            if (typeof res?.revision === 'number') {
              knownCloudRevisions.set(key, res.revision)
            }
            if (getSlotEpoch(key) === mySlotEpoch) {
              clearConflict(slot)
              await localStore.remove(key)
              if (slot === 0) {
                const legacyKey = legacyLocalStorageKey(identity)
                if (legacyKey) safeStorageRemove(legacyKey)
              }
              await refreshSlots({ skipAutoSync: true })
            }
          }
          return { ok: true, source: 'cloud', revision: res?.revision ?? knownRev }
        } catch (err) {
          if (isConflictError(err)) {
            const current = err?.data?.current || null
            if (current?.revision != null) knownCloudRevisions.set(key, Number(current.revision))
            const persisted = await writeLocalSlotRecord(
              identity,
              slot,
              existingLocal?.bytes || null,
              existingLocal?.thumbBytes || null,
              {
                pendingSync: false,
                pendingDelete: true,
                deletedAt: Date.now(),
                updatedAt: Date.now(),
                baseRevision: knownRev,
                cloudRevision: current?.revision ?? knownRev,
                conflictCloudMeta: current,
              },
            )
            setConflict(slot, {
              slot,
              kind: 'delete',
              localRecord: persisted.record || existingLocal,
              cloudMeta: current,
              errorMessage: '云端存档已在其他设备更新，请确认是否仍要删除',
            })
            await refreshSlots({ skipAutoSync: true })
            return { ok: false, conflict: true, current, error: err }
          }
          if (isNetworkOrTransientError(err)) {
            // Offline / transient: keep local tombstone so reconnect replays delete and cloud never silently resurrects
            await writeLocalSlotRecord(
              identity,
              slot,
              existingLocal?.bytes || null,
              existingLocal?.thumbBytes || null,
              {
                pendingSync: false,
                pendingDelete: true,
                deletedAt: Date.now(),
                updatedAt: Date.now(),
                baseRevision: knownRev,
                cloudRevision: knownRev,
              },
            )
            await refreshSlots({ skipAutoSync: true })
            return {
              ok: true,
              source: 'local-tombstone',
              pendingDelete: true,
              error: err,
              errorMessage: '当前离线，已标记待删除，恢复联网后同步至云端',
            }
          }
          // 401/403/400: do not swallow error or remove local copy
          throw err
        }
      }

      await localStore.remove(key)
      if (slot === 0) {
        const legacyKey = legacyLocalStorageKey(identity)
        if (legacyKey) safeStorageRemove(legacyKey)
      }
      clearConflict(slot)
      await refreshSlots({ skipAutoSync: true })
      return { ok: true, source: 'local' }
    })
  }

  async function importSlotFile(slot, fileOrBlob, { strict = true, save = true } = {}) {
    const targetSlot = STATE_SLOTS.includes(slot) ? slot : activeManualSlot.value
    const bytes = await toUint8Array(fileOrBlob)
    const validation = validateStateBytes(bytes, resolveMaxStateBytes(), { strict })
    if (!validation.valid) {
      throw new Error(validation.message)
    }
    const blob = new Blob([bytes], { type: 'application/octet-stream' })
    if (!save) {
      return { blob, bytes, slot: targetSlot }
    }
    const saveRes = await saveToSlot(targetSlot, { state: blob, thumbnail: null })
    return { blob, ...saveRes, slot: targetSlot }
  }

  async function loadSram() {
    const identity = getIdentity?.()
    const prefix = buildKeyPrefix(identity)
    const callEpoch = stateEpoch
    if (!prefix || !identity?.romId) return null

    const local = await readLocalSlotRecord(identity, SRAM_SLOT)
    const authed = Boolean(isAuthenticated?.() && typeof apiClient?.saveLoad === 'function')
    const sramKey = `${prefix}:${SRAM_SLOT}`

    if (authed) {
      let cloudSramMeta = null
      let gotMeta = false
      if (typeof apiClient?.saveSlots === 'function') {
        try {
          const slotsRes = await apiClient.saveSlots(identity.romId, identity.buildId)
          gotMeta = true
          cloudSramMeta = slotsRes?.sram || null
          if (hasServerRevision(cloudSramMeta)) {
            knownCloudRevisions.set(sramKey, cloudSramMeta.revision)
          }
        } catch {
          gotMeta = false
        }
      }

      if (gotMeta) {
        const cloudActive = isCloudActive(cloudSramMeta)
        const cloudTombstone = isCloudTombstone(cloudSramMeta)

        // If local has pendingSync, ALWAYS verify revision before trusting local!
        if (local?.pendingSync && local?.bytes?.byteLength) {
          const conflict = detectLocalVsCloudConflict(local, cloudSramMeta)
          if (conflict) {
            setConflict(SRAM_SLOT, {
              slot: SRAM_SLOT,
              kind: 'sram',
              localRecord: local,
              cloudMeta: conflict.cloudMeta,
              errorMessage: cloudTombstone
                ? '云端游戏内存档已删除，但本地仍有未同步改动'
                : '云端已有更新的游戏内存档，已暂停自动覆盖，请手动选择保留哪一份',
            })
            if (cloudActive) {
              try {
                const cloudBlob = await apiClient.saveLoad(identity.romId, identity.buildId, SRAM_SLOT)
                if (cloudBlob && cloudBlob.size > 0) {
                  const bytes = new Uint8Array(await cloudBlob.arrayBuffer())
                  if (callEpoch === stateEpoch && buildKeyPrefix(getIdentity?.()) === prefix) {
                    lastLocalSramPrefix = prefix
                    lastLocalSramBytes = bytes
                    lastCloudSramPrefix = prefix
                    lastCloudSramBytes = bytes
                    sramGuard.value = { active: true, slot: SRAM_SLOT, at: Date.now(), dirtyBytes: local.bytes }
                  }
                  return new Blob([bytes], { type: 'application/octet-stream' })
                }
              } catch {}
            }
            // Cloud deleted or unreachable: pause auto-overwrite and start empty until resolved
            sramGuard.value = { active: true, slot: SRAM_SLOT, at: Date.now(), dirtyBytes: local.bytes }
            return null
          }

          // No conflict: local pending edit sits cleanly on top of cloud revision
          if (callEpoch === stateEpoch && buildKeyPrefix(getIdentity?.()) === prefix) {
            lastLocalSramPrefix = prefix
            lastLocalSramBytes = new Uint8Array(local.bytes)
          }
          return new Blob([local.bytes], { type: 'application/octet-stream' })
        }

        // Local is clean/absent: follow cloud
        if (cloudActive) {
          try {
            const cloudBlob = await apiClient.saveLoad(identity.romId, identity.buildId, SRAM_SLOT)
            if (cloudBlob && cloudBlob.size > 0) {
              const bytes = new Uint8Array(await cloudBlob.arrayBuffer())
              if (callEpoch === stateEpoch && buildKeyPrefix(getIdentity?.()) === prefix) {
                lastLocalSramPrefix = prefix
                lastLocalSramBytes = bytes
                lastCloudSramPrefix = prefix
                lastCloudSramBytes = bytes
              }
              await writeLocalSlotRecord(identity, SRAM_SLOT, bytes, null, {
                pendingSync: false,
                updatedAt: toTimestampMs(cloudSramMeta.updatedAt) || Date.now(),
                baseRevision: cloudSramMeta.revision ?? 0,
                cloudRevision: cloudSramMeta.revision ?? 0,
              })
              return new Blob([bytes], { type: 'application/octet-stream' })
            }
          } catch {}
        } else if (local && !local.pendingSync) {
          await localStore.remove(sramKey)
          return null
        } else {
          return null
        }
      } else {
        // Could not fetch metadata (offline/transient): try cloud direct then fall back to local
        if (!local?.pendingSync) {
          try {
            const cloudBlob = await apiClient.saveLoad(identity.romId, identity.buildId, SRAM_SLOT)
            if (cloudBlob && cloudBlob.size > 0) {
              const bytes = new Uint8Array(await cloudBlob.arrayBuffer())
              if (callEpoch === stateEpoch && buildKeyPrefix(getIdentity?.()) === prefix) {
                lastLocalSramPrefix = prefix
                lastLocalSramBytes = bytes
                lastCloudSramPrefix = prefix
                lastCloudSramBytes = bytes
              }
              return new Blob([bytes], { type: 'application/octet-stream' })
            }
          } catch {}
        }
      }
    }

    if (local?.bytes?.byteLength && !local.pendingDelete) {
      if (callEpoch === stateEpoch && buildKeyPrefix(getIdentity?.()) === prefix) {
        lastLocalSramPrefix = prefix
        lastLocalSramBytes = new Uint8Array(local.bytes)
      }
      return new Blob([local.bytes], { type: 'application/octet-stream' })
    }
    return null
  }

  function markStateLoaded(slot) {
    if (!STATE_SLOTS.includes(slot)) return
    // Only need to guard SRAM auto-overwrite if a cloud/local SRAM already exists
    if (sramInfo.value.exists || (lastCloudSramBytes && lastCloudSramBytes.byteLength > 0)) {
      sramGuard.value = { active: true, slot, at: Date.now(), dirtyBytes: null }
    }
  }

  async function acceptSramOverwrite() {
    const bytes = sramGuard.value.dirtyBytes
    const identity = getIdentity?.()
    sramGuard.value = { active: false, slot: null, at: 0, dirtyBytes: null }
    if (!bytes?.byteLength || !identity) return false
    return syncSramIfChanged(bytes, { force: true })
  }

  function rejectSramOverwrite() {
    sramGuard.value = { active: false, slot: null, at: 0, dirtyBytes: null }
    if (lastCloudSramBytes) {
      lastLocalSramBytes = new Uint8Array(lastCloudSramBytes)
    }
  }

  async function syncSramIfChanged(input, { force = false } = {}) {
    const identity = getIdentity?.()
    const prefix = buildKeyPrefix(identity)
    if (!prefix || !identity?.romId || !input) return false

    const key = `${prefix}:${SRAM_SLOT}`
    const callResetEpoch = resetEpoch
    const mySlotEpoch = bumpSlotEpoch(key)
    return runSlotSerial(key, async () => {
      if (callResetEpoch !== resetEpoch || buildKeyPrefix(getIdentity?.()) !== prefix) return false
      const bytes = await toUint8Array(input)
      if (!bytes || bytes.byteLength === 0) return false

      // If user just loaded an older save state or hit an SRAM conflict, never silently overwrite cloud SRAM!
      if (!force && sramGuard.value.active) {
        const sameAsCloud = lastCloudSramPrefix === prefix && bytesEqual(lastCloudSramBytes, bytes)
        if (!sameAsCloud) {
          sramGuard.value = { ...sramGuard.value, dirtyBytes: new Uint8Array(bytes) }
        }
        return false
      }

      const authed = Boolean(isAuthenticated?.() && typeof apiClient?.saveUpload === 'function')
      const localUnchanged = lastLocalSramPrefix === prefix && bytesEqual(lastLocalSramBytes, bytes)
      const cloudUnchanged = !authed || (lastCloudSramPrefix === prefix && bytesEqual(lastCloudSramBytes, bytes))

      if (!force && localUnchanged && cloudUnchanged) {
        return false
      }

      const existingLocal = await readLocalSlotRecord(identity, SRAM_SLOT)
      const knownRev = knownCloudRevisions.has(key)
        ? knownCloudRevisions.get(key)
        : 0
      const expectedBaseRev = existingLocal?.pendingSync ? existingLocal.baseRevision : knownRev

      const nowMs = Date.now()
      if (force || !localUnchanged) {
        await writeLocalSlotRecord(identity, SRAM_SLOT, bytes, null, {
          pendingSync: true,
          updatedAt: nowMs,
          baseRevision: expectedBaseRev,
          cloudRevision: knownRev,
        })
        if (callResetEpoch === resetEpoch && getSlotEpoch(key) === mySlotEpoch) {
          lastLocalSramPrefix = prefix
          lastLocalSramBytes = new Uint8Array(bytes)
        }
      }

      if (authed && (force || !cloudUnchanged)) {
        try {
          const uploaded = await apiClient.saveUpload(
            identity.romId,
            identity.buildId,
            new Blob([bytes], { type: 'application/octet-stream' }),
            SRAM_SLOT,
            { baseRevision: expectedBaseRev, force },
          )
          const newRev = typeof uploaded?.revision === 'number' ? uploaded.revision : expectedBaseRev + 1
          if (callResetEpoch === resetEpoch) {
            knownCloudRevisions.set(key, newRev)
            clearConflict(SRAM_SLOT)
            await writeLocalSlotRecord(identity, SRAM_SLOT, bytes, null, {
              pendingSync: false,
              updatedAt: toTimestampMs(uploaded?.updatedAt) || nowMs,
              baseRevision: newRev,
              cloudRevision: newRev,
              conflictCloudMeta: null,
            })
            lastCloudSramPrefix = prefix
            lastCloudSramBytes = new Uint8Array(bytes)
            sramInfo.value = {
              exists: true,
              size: bytes.byteLength,
              updatedAt: toTimestampMs(uploaded?.updatedAt) || nowMs,
              source: 'cloud',
              revision: newRev,
              pendingSync: false,
              memoryOnly: false,
              hasConflict: false,
            }
          }
        } catch (err) {
          if (isConflictError(err)) {
            const current = err?.data?.current || null
            if (current?.revision != null) knownCloudRevisions.set(key, Number(current.revision))
            const saved = await writeLocalSlotRecord(identity, SRAM_SLOT, bytes, null, {
              pendingSync: true,
              updatedAt: nowMs,
              baseRevision: expectedBaseRev,
              cloudRevision: current?.revision ?? knownRev,
              conflictCloudMeta: current,
            })
            setConflict(SRAM_SLOT, {
              slot: SRAM_SLOT,
              kind: 'sram',
              localRecord: saved.record,
              cloudMeta: current,
              errorMessage: err.message || '云端游戏内存档已更新，请选择保留哪一份',
            })
            sramGuard.value = { active: true, slot: SRAM_SLOT, at: Date.now(), dirtyBytes: new Uint8Array(bytes) }
          }
          // Otherwise keep pendingSync: true so next tick / online event retries
        }
      }

      return true
    })
  }

  /**
   * 关页（pagehide）时尽力保存：始终先尝试写入本地 IDB，
   * 若已登录且 SRAM <= 60KB 且无冲突/守卫，使用 fetch(..., { keepalive: true }) 发送。
   */
  function flushSramKeepalive(input) {
    const identity = getIdentity?.()
    const prefix = buildKeyPrefix(identity)
    if (!prefix || !identity?.romId || !input) return false
    const bytes = input instanceof Uint8Array
      ? input
      : (input instanceof ArrayBuffer ? new Uint8Array(input) : null)
    if (!bytes || bytes.byteLength === 0) return false
    if (sramGuard.value.active || (SRAM_SLOT in conflicts.value)) return false

    const localUnchanged = lastLocalSramPrefix === prefix && bytesEqual(lastLocalSramBytes, bytes)
    const cloudUnchanged = !isAuthenticated?.() || (lastCloudSramPrefix === prefix && bytesEqual(lastCloudSramBytes, bytes))
    if (localUnchanged && cloudUnchanged) return false

    const key = `${prefix}:${SRAM_SLOT}`
    const knownRev = knownCloudRevisions.get(key) ?? 0
    // Fire-and-forget local durability write
    writeLocalSlotRecord(identity, SRAM_SLOT, bytes, null, {
      pendingSync: true,
      updatedAt: Date.now(),
      baseRevision: knownRev,
      cloudRevision: knownRev,
    }).catch(() => {})

    if (
      isAuthenticated?.() &&
      typeof fetch === 'function' &&
      bytes.byteLength <= KEEPALIVE_MAX_BYTES
    ) {
      const url = `/api/saves/${encodeURIComponent(identity.romId)}?buildId=${encodeURIComponent(identity.buildId)}&slot=${SRAM_SLOT}&baseRevision=${encodeURIComponent(knownRev)}`
      try {
        fetch(url, {
          method: 'POST',
          body: new Uint8Array(bytes),
          headers: { 'Content-Type': 'application/octet-stream' },
          credentials: 'include',
          keepalive: true,
        }).catch(() => {})
        return true
      } catch {
        return false
      }
    }
    return false
  }

  async function syncPendingSlots({ prefetchedCloud = null } = {}) {
    if (syncPendingPromise) return syncPendingPromise
    const identity = getIdentity?.()
    const prefix = buildKeyPrefix(identity)
    if (!prefix || !identity?.romId || !isAuthenticated?.()) {
      return { synced: 0, conflicts: 0, failed: 0 }
    }

    syncPendingPromise = (async () => {
      syncingPending.value = true
      let synced = 0
      let conflictCount = 0
      let failed = 0
      try {
        let cloudBySlot = prefetchedCloud?.cloudBySlot || null
        let cloudSram = prefetchedCloud?.cloudSram ?? null
        if (!cloudBySlot && typeof apiClient?.saveSlots === 'function') {
          const res = await apiClient.saveSlots(identity.romId, identity.buildId)
          cloudBySlot = new Map()
          for (const item of res?.slots || []) {
            cloudBySlot.set(item.slot, item)
            if (hasServerRevision(item)) {
              knownCloudRevisions.set(`${prefix}:${item.slot}`, item.revision)
            }
          }
          cloudSram = res?.sram || null
          if (hasServerRevision(cloudSram)) {
            knownCloudRevisions.set(`${prefix}:${SRAM_SLOT}`, cloudSram.revision)
          }
        }
        if (!cloudBySlot) return { synced, conflicts: conflictCount, failed }

        for (const slot of [...STATE_SLOTS, SRAM_SLOT]) {
          if (slot === SRAM_SLOT && sramGuard.value.active) continue
          const key = `${prefix}:${slot}`
          const local = await readLocalSlotRecord(identity, slot)
          if (!local || (!local.pendingSync && !local.pendingDelete)) continue
          const cloud = slot === SRAM_SLOT ? cloudSram : cloudBySlot.get(slot)

          if (local.pendingDelete) {
            if (!cloud || isCloudTombstone(cloud)) {
              await localStore.remove(key)
              synced += 1
              continue
            }
            if (hasServerRevision(cloud) && cloud.revision !== local.baseRevision) {
              setConflict(slot, {
                slot,
                kind: 'delete',
                localRecord: local,
                cloudMeta: cloud,
                errorMessage: '云端存档已在其他设备更新，请确认是否仍要删除',
              })
              conflictCount += 1
              continue
            }
            try {
              const rawBaseRev = Number(local.baseRevision)
              const deleteOpts = Number.isInteger(rawBaseRev) && local.baseRevision !== null && local.baseRevision !== undefined && rawBaseRev >= 0
                ? { baseRevision: rawBaseRev }
                : { force: true }
              const delRes = await apiClient.saveDelete(identity.romId, identity.buildId, slot, deleteOpts)
              if (typeof delRes?.revision === 'number') knownCloudRevisions.set(key, delRes.revision)
              await localStore.remove(key)
              clearConflict(slot)
              synced += 1
            } catch (err) {
              if (isConflictError(err)) {
                setConflict(slot, {
                  slot,
                  kind: 'delete',
                  localRecord: local,
                  cloudMeta: err?.data?.current || cloud,
                  errorMessage: '云端存档已在其他设备更新，请确认是否仍要删除',
                })
                conflictCount += 1
              } else {
                failed += 1
              }
            }
            continue
          }

          if (!local.bytes?.byteLength || local.syncRejectedReason) continue
          const conflict = detectLocalVsCloudConflict(local, cloud)
          if (conflict) {
            setConflict(slot, {
              slot,
              kind: conflict.kind,
              localRecord: local,
              cloudMeta: conflict.cloudMeta,
              errorMessage: isCloudTombstone(conflict.cloudMeta)
                ? '云端存档已在其他设备删除，但本地有未同步的新进度'
                : '云端与本地均修改了此存档，请选择保留哪一份',
            })
            conflictCount += 1
            continue
          }

          try {
            const uploaded = await uploadStateAtomically(identity, slot, local.bytes, local.thumbBytes, {
              baseRevision: local.baseRevision,
              force: false,
            })
            const newRev = typeof uploaded?.revision === 'number' ? uploaded.revision : local.baseRevision + 1
            knownCloudRevisions.set(key, newRev)
            await writeLocalSlotRecord(identity, slot, local.bytes, local.thumbBytes, {
              pendingSync: false,
              pendingDelete: false,
              updatedAt: toTimestampMs(uploaded?.updatedAt) || local.updatedAt,
              baseRevision: newRev,
              cloudRevision: newRev,
              conflictCloudMeta: null,
            })
            clearConflict(slot)
            if (slot === SRAM_SLOT) {
              lastCloudSramPrefix = prefix
              lastCloudSramBytes = new Uint8Array(local.bytes)
            }
            synced += 1
          } catch (err) {
            if (isConflictError(err)) {
              const current = err?.data?.current || null
              if (current?.revision != null) knownCloudRevisions.set(key, Number(current.revision))
              await writeLocalSlotRecord(identity, slot, local.bytes, local.thumbBytes, {
                pendingSync: true,
                updatedAt: local.updatedAt,
                baseRevision: local.baseRevision,
                cloudRevision: current?.revision ?? local.cloudRevision,
                conflictCloudMeta: current,
              })
              setConflict(slot, {
                slot,
                kind: slot === SRAM_SLOT ? 'sram' : 'save',
                localRecord: local,
                cloudMeta: current,
                errorMessage: err.message || '云端已有更新版本，请选择要保留哪一份',
              })
              conflictCount += 1
            } else if (isHardClientRejectError(err)) {
              await writeLocalSlotRecord(identity, slot, local.bytes, local.thumbBytes, {
                pendingSync: false,
                updatedAt: local.updatedAt,
                baseRevision: local.baseRevision,
                cloudRevision: local.cloudRevision,
                syncRejectedReason: err.message || `云端拒绝保存 (${err.status})`,
              })
              failed += 1
            } else {
              failed += 1
            }
          }
        }

        await refreshSlots({ skipAutoSync: true })
        return { synced, conflicts: conflictCount, failed }
      } catch {
        return { synced, conflicts: conflictCount, failed: failed + 1 }
      } finally {
        syncingPending.value = false
        syncPendingPromise = null
      }
    })()

    return syncPendingPromise
  }

  async function resolveConflict(slot, choice) {
    const identity = getIdentity?.()
    const prefix = buildKeyPrefix(identity)
    const entry = conflicts.value[slot]
    if (!prefix || !identity?.romId || !entry) return { ok: false }
    const key = `${prefix}:${slot}`

    if (choice === 'cloud') {
      // Discard local pending edit/delete and accept cloud version
      await localStore.remove(key)
      clearConflict(slot)
      if (slot === SRAM_SLOT) {
        sramGuard.value = { active: false, slot: null, at: 0, dirtyBytes: null }
        lastLocalSramBytes = null
        lastCloudSramBytes = null
      }
      await refreshSlots({ skipAutoSync: true })
      return { ok: true, choice: 'cloud' }
    }

    if (choice === 'local') {
      if (entry.kind === 'delete') {
        const expectedRev = entry.cloudMeta?.revision
        const opts = typeof expectedRev === 'number' && Number.isInteger(expectedRev) && expectedRev >= 0
          ? { baseRevision: expectedRev }
          : { force: true }
        const res = await apiClient.saveDelete(identity.romId, identity.buildId, slot, opts)
        if (typeof res?.revision === 'number') knownCloudRevisions.set(key, res.revision)
        await localStore.remove(key)
        clearConflict(slot)
        await refreshSlots({ skipAutoSync: true })
        return { ok: true, choice: 'local' }
      }

      const local = entry.localRecord || await readLocalSlotRecord(identity, slot)
      if (!local?.bytes?.byteLength) {
        await localStore.remove(key)
        clearConflict(slot)
        await refreshSlots({ skipAutoSync: true })
        return { ok: false }
      }
      if (slot === SRAM_SLOT) {
        const ok = await syncSramIfChanged(local.bytes, { force: true })
        if (ok) {
          sramGuard.value = { active: false, slot: null, at: 0, dirtyBytes: null }
          clearConflict(SRAM_SLOT)
          await refreshSlots({ skipAutoSync: true })
        }
        return { ok, choice: 'local' }
      }
      const res = await saveToSlot(slot, {
        state: local.bytes,
        thumbnail: local.thumbBytes,
        force: true,
      })
      return { ok: res.source === 'cloud', choice: 'local', result: res }
    }

    return { ok: false }
  }

  async function loadOtherVersionSaves() {
    const identity = getIdentity?.()
    if (!identity?.romId || !isAuthenticated?.() || typeof apiClient?.savesMine !== 'function') {
      otherVersionSaves.value = []
      otherSavesError.value = null
      return []
    }
    otherSavesLoading.value = true
    otherSavesError.value = null
    try {
      const res = await apiClient.savesMine({ romId: identity.romId, limit: 50 })
      const all = Array.isArray(res?.saves) ? res.saves : []
      otherVersionSaves.value = all.filter((s) => s.romBuildId !== identity.buildId)
      return otherVersionSaves.value
    } catch (err) {
      otherSavesError.value = err?.message || '获取其他版本存档失败'
      return []
    } finally {
      otherSavesLoading.value = false
    }
  }

  async function downloadOtherSave(saveItem) {
    if (!saveItem || typeof apiClient?.saveLoad !== 'function') return null
    return apiClient.saveLoad(saveItem.romId, saveItem.romBuildId, saveItem.slot)
  }

  async function deleteOtherSave(saveItem) {
    if (!saveItem || typeof apiClient?.saveDelete !== 'function') return { ok: false }
    const rev = Number(saveItem.revision)
    const opts = saveItem.revision !== null && saveItem.revision !== undefined && Number.isInteger(rev) && rev >= 0
      ? { baseRevision: rev }
      : { force: true }
    const res = await apiClient.saveDelete(saveItem.romId, saveItem.romBuildId, saveItem.slot, opts)
    await loadOtherVersionSaves()
    return res
  }

  function resetSyncState() {
    stateEpoch += 1
    resetEpoch += 1
    lastLocalSramPrefix = null
    lastLocalSramBytes = null
    lastCloudSramPrefix = null
    lastCloudSramBytes = null
    primedPrefix = null
    conflicts.value = {}
    loadError.value = null
    sramGuard.value = { active: false, slot: null, at: 0, dirtyBytes: null }
    otherVersionSaves.value = []
    otherSavesError.value = null
    knownCloudRevisions.clear()
    activeManualSlot.value = readStoredSlot()
    autoSaveOnExit.value = readStoredAutoSave()
    revokeObjectUrls()
  }

  return {
    slots,
    sramInfo,
    loading,
    loadError,
    conflicts,
    conflictList,
    pendingCount,
    syncingPending,
    sramGuard,
    otherVersionSaves,
    otherSavesLoading,
    otherSavesError,
    activeManualSlot,
    autoSaveOnExit,
    setActiveManualSlot,
    setAutoSaveOnExit,
    refreshSlots,
    saveToSlot,
    loadFromSlot,
    quickLoadLatest,
    deleteSlot,
    importSlotFile,
    loadSram,
    syncSramIfChanged,
    flushSramKeepalive,
    syncPendingSlots,
    resolveConflict,
    markStateLoaded,
    acceptSramOverwrite,
    rejectSramOverwrite,
    findLegacyUnscopedSaves,
    resolveLegacyUnscopedSave,
    loadOtherVersionSaves,
    downloadOtherSave,
    deleteOtherSave,
    resetSyncState,
    dispose: resetSyncState,
  }
}

export function useSaveSlots({ getIdentity, isAuthenticated, getMaxStateBytes }) {
  const manager = createSaveSlotsManager({ getIdentity, isAuthenticated, getMaxStateBytes })

  const onOnline = () => {
    if (isAuthenticated?.()) {
      manager.syncPendingSlots().catch(() => {})
    }
  }
  if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
    window.addEventListener('online', onOnline)
  }

  watch(
    () => [buildKeyPrefix(getIdentity?.()), Boolean(isAuthenticated?.())],
    ([nextPrefix, nextAuthed], [prevPrefix, prevAuthed] = []) => {
      if (nextPrefix !== prevPrefix || nextAuthed !== prevAuthed) {
        manager.resetSyncState()
      }
      if (nextPrefix) manager.refreshSlots()
    },
    { immediate: true },
  )

  onBeforeUnmount(() => {
    if (typeof window !== 'undefined' && typeof window.removeEventListener === 'function') {
      window.removeEventListener('online', onOnline)
    }
    manager.dispose()
  })

  return manager
}
