import assert from 'node:assert/strict'
import test from 'node:test'

import {
  createSaveSlotsManager,
  isValidPngBytes,
  validateStateBytes,
  SRAM_SLOT,
} from '../../src/composables/useSaveSlots.js'

const SAMPLE_PNG_BYTES = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=',
  'base64',
)
const SAMPLE_PNG = new Blob([SAMPLE_PNG_BYTES], { type: 'image/png' })

function makeValidRzipState(tag = 'STATE') {
  const header = Buffer.from('#RZIPv1#\x01\x00\x00\x00\x00\x00\x00\x00\x20\x00\x00\x00')
  const payload = Buffer.from(`:${tag}:` + '\x00'.repeat(32))
  return new Blob([Buffer.concat([header, payload])])
}

function createMockStorage() {
  const map = new Map()
  return {
    getItem: (k) => (map.has(k) ? map.get(k) : null),
    setItem: (k, v) => map.set(k, String(v)),
    removeItem: (k) => map.delete(k),
  }
}

function createMockIdb({ failPutError = null } = {}) {
  const store = new Map()
  return {
    _store: store,
    open() {
      const req = {
        result: {
          objectStoreNames: { contains: () => true },
          createObjectStore() {},
          transaction(_name, mode) {
            const tx = {
              error: null,
              oncomplete: null,
              onerror: null,
              onabort: null,
              objectStore() {
                return {
                  get(key) {
                    const r = { result: undefined, onsuccess: null, onerror: null }
                    queueMicrotask(() => {
                      r.result = store.get(key) ?? undefined
                      r.onsuccess?.()
                    })
                    return r
                  },
                  put(record) {
                    queueMicrotask(() => {
                      if (failPutError && mode === 'readwrite') {
                        tx.error = failPutError
                        tx.onerror?.({ target: tx })
                        return
                      }
                      store.set(record.key, record)
                      tx.oncomplete?.()
                    })
                  },
                  delete(key) {
                    queueMicrotask(() => {
                      store.delete(key)
                      tx.oncomplete?.()
                    })
                  },
                }
              },
            }
            return tx
          },
        },
        onsuccess: null,
        onerror: null,
        onupgradeneeded: null,
      }
      queueMicrotask(() => req.onsuccess?.())
      return req
    },
  }
}

function makeBuildIdentity(userId = 10) {
  return {
    userId,
    romId: 7,
    buildId: 41,
    coreArtifactFingerprint: 'core-fp-41',
    contentManifestSha256: 'manifest-sha-41',
  }
}

function makeConflictError(current) {
  const err = new Error('云端已有更新版本，请选择要保留哪一份')
  err.status = 409
  err.code = 'save_conflict'
  err.data = { code: 'save_conflict', current }
  return err
}

function createFakeCloudServer() {
  const rows = new Map() // `${uid}:${slot}` -> { row, blob, thumb }
  let clock = 1_700_000_000_000
  let currentUserId = 10

  function k(slot) {
    return `${currentUserId}:${slot}`
  }

  return {
    setUser(uid) { currentUserId = uid },
    getRow(uid, slot) { return rows.get(`${uid}:${slot}`) || null },
    rawSet(uid, slot, { blob, thumb = null, revision = 1, updatedAt = ++clock, deletedAt = null }) {
      rows.set(`${uid}:${slot}`, {
        blob,
        thumb,
        row: {
          id: slot + 100,
          romId: 7,
          romBuildId: 41,
          slot,
          size: deletedAt ? 0 : (blob?.size || 0),
          revision,
          updatedAt,
          deletedAt,
        },
      })
    },
    thumbUploadCalls: 0,
    multipartCalls: 0,
    api: {
      async saveSlots(romId, buildId) {
        const slots = []
        let sram = { exists: false, size: null, revision: null, updatedAt: null, deletedAt: null }
        for (const [key, entry] of rows.entries()) {
          if (!key.startsWith(`${currentUserId}:`)) continue
          const { row, thumb } = entry
          if (row.slot === SRAM_SLOT) {
            sram = row.deletedAt
              ? { exists: false, size: null, revision: row.revision, updatedAt: row.updatedAt, deletedAt: row.deletedAt }
              : { exists: true, size: row.size, revision: row.revision, updatedAt: row.updatedAt, deletedAt: null }
          } else {
            slots.push({
              ...row,
              hasThumbnail: Boolean(!row.deletedAt && thumb),
              thumbnailUrl: (!row.deletedAt && thumb)
                ? `/api/saves/${romId}/thumbnail?buildId=${buildId}&slot=${row.slot}&v=${row.updatedAt}`
                : null,
            })
          }
        }
        slots.sort((a, b) => a.slot - b.slot)
        return { slots, sram }
      },
      async saveUploadMultipart(romId, buildId, { state, thumbnail, slot = 0, baseRevision = 0, force = false }) {
        this._multipartCount = (this._multipartCount || 0) + 1
        return this.saveUpload(romId, buildId, state, slot, { baseRevision, force, thumbnail })
      },
      async saveUpload(romId, buildId, blob, slot = 0, { baseRevision = 0, force = false, thumbnail = null } = {}) {
        const key = k(slot)
        const existing = rows.get(key)
        const currentRev = existing?.row?.revision ?? 0
        if (!force && Number(baseRevision) !== currentRev) {
          throw makeConflictError(existing
            ? {
                revision: existing.row.revision,
                updatedAt: existing.row.updatedAt,
                size: existing.row.deletedAt ? 0 : existing.row.size,
                deletedAt: existing.row.deletedAt,
              }
            : { revision: 0, updatedAt: clock, size: 0, deletedAt: null })
        }
        clock += 1000
        const nextRev = currentRev + 1
        const bytes = Buffer.from(await blob.arrayBuffer())
        const nextRow = {
          id: slot + 100,
          romId,
          romBuildId: buildId,
          slot,
          size: bytes.length,
          revision: nextRev,
          updatedAt: clock,
          deletedAt: null,
        }
        rows.set(key, { blob: new Blob([bytes]), thumb: thumbnail || null, row: nextRow })
        return {
          ...nextRow,
          hasThumbnail: Boolean(thumbnail),
          thumbnailUrl: thumbnail
            ? `/api/saves/${romId}/thumbnail?buildId=${buildId}&slot=${slot}&v=${clock}`
            : null,
        }
      },
      async saveThumbnailUpload() {
        throw new Error('saveThumbnailUpload must not be called when using atomic multipart save')
      },
      async saveLoad(_romId, _buildId, slot = 0) {
        const entry = rows.get(k(slot))
        if (!entry || entry.row.deletedAt) return null
        return entry.blob
      },
      async saveDelete(_romId, _buildId, slot = 0, { baseRevision } = {}) {
        const key = k(slot)
        const existing = rows.get(key)
        if (!existing) return { ok: true, revision: 0, deletedAt: null }
        if (baseRevision !== undefined && Number(baseRevision) !== existing.row.revision) {
          throw makeConflictError({
            revision: existing.row.revision,
            updatedAt: existing.row.updatedAt,
            size: existing.row.deletedAt ? 0 : existing.row.size,
            deletedAt: existing.row.deletedAt,
          })
        }
        clock += 1000
        const nextRev = existing.row.revision + 1
        rows.set(key, {
          blob: null,
          thumb: null,
          row: { ...existing.row, size: 0, revision: nextRev, updatedAt: clock, deletedAt: clock },
        })
        return { ok: true, revision: nextRev, deletedAt: clock }
      },
    },
  }
}

test('authenticated mode uses atomic multipart upload with revision, thumbnails, activeManualSlot, and quickLoadLatest', async () => {
  const cloud = createFakeCloudServer()
  const manager = createSaveSlotsManager({
    getIdentity: () => makeBuildIdentity(10),
    isAuthenticated: () => true,
    apiClient: cloud.api,
    storage: createMockStorage(),
    idbFactory: createMockIdb(),
  })

  await manager.refreshSlots()
  assert.equal(manager.slots.value.length, 6)
  assert.equal(manager.slots.value.every((s) => !s.exists), true)
  assert.equal(manager.activeManualSlot.value, 1)
  assert.equal(manager.autoSaveOnExit.value, true)

  const res2 = await manager.saveToSlot(2, {
    state: new Blob(['SLOT-2-DATA']),
    thumbnail: SAMPLE_PNG,
  })
  assert.equal(res2.source, 'cloud')
  assert.equal(res2.revision, 1)
  assert.equal(manager.activeManualSlot.value, 2)
  const slot2 = manager.slots.value.find((s) => s.slot === 2)
  assert.equal(slot2.exists, true)
  assert.equal(slot2.source, 'cloud')
  assert.equal(slot2.hasThumbnail, true)
  assert.equal(slot2.revision, 1)
  assert.match(slot2.thumbnailUrl, /slot=2/)

  await manager.saveToSlot(0, { state: new Blob(['AUTO-SLOT-NEWER']) })
  assert.equal(manager.activeManualSlot.value, 2)

  const latest = await manager.quickLoadLatest()
  assert.equal(latest.slot, 0)
  assert.equal(latest.source, 'cloud')
  assert.equal(await latest.blob.text(), 'AUTO-SLOT-NEWER')

  await manager.deleteSlot(0)
  const nextLatest = await manager.quickLoadLatest()
  assert.equal(nextLatest.slot, 2)
  assert.equal(await nextLatest.blob.text(), 'SLOT-2-DATA')
})

test('user isolation prevents cross-account leakage and SRAM overwrite on shared browser', async () => {
  const sharedStorage = createMockStorage()
  const sharedIdb = createMockIdb()
  const cloud = createFakeCloudServer()
  let uid = 1
  let authed = false

  const manager = createSaveSlotsManager({
    getIdentity: () => makeBuildIdentity(uid),
    isAuthenticated: () => authed,
    apiClient: cloud.api,
    storage: sharedStorage,
    idbFactory: sharedIdb,
  })

  // Alice saves offline slot 1 and SRAM
  uid = 1
  authed = false
  await manager.saveToSlot(1, { state: new Blob(['ALICE-SECRET-SLOT1']) })
  await manager.syncSramIfChanged(Buffer.from('ALICE-SECRET-SRAM'))

  // Switch to Bob online on same browser
  manager.resetSyncState()
  uid = 2
  authed = true
  cloud.setUser(2)
  await manager.refreshSlots()

  const bobSlot1 = manager.slots.value.find((s) => s.slot === 1)
  assert.equal(bobSlot1.exists, false)
  assert.equal(await manager.loadFromSlot(1), null)
  assert.equal(await manager.loadSram(), null)
  assert.equal(cloud.getRow(2, SRAM_SLOT), null)
})

test('guest auto-migrates legacy localStorage slot 0 while authed accounts require explicit confirmation', async () => {
  const storage = createMockStorage()
  const idb = createMockIdb()
  const baseId = {
    romId: 7,
    buildId: 41,
    coreArtifactFingerprint: 'core-fp-41',
    contentManifestSha256: 'manifest-sha-41',
  }
  const legacyKey = `state:${baseId.buildId}:${baseId.coreArtifactFingerprint}:${baseId.contentManifestSha256}`
  storage.setItem(legacyKey, Buffer.from('LEGACY-LOCAL-SLOT-0').toString('base64'))

  // Guest mode auto-migrates safely
  const guestMgr = createSaveSlotsManager({
    getIdentity: () => ({ ...baseId, userId: 'guest' }),
    isAuthenticated: () => false,
    apiClient: {},
    storage,
    idbFactory: idb,
  })
  await guestMgr.refreshSlots()
  const slot0 = guestMgr.slots.value.find((s) => s.slot === 0)
  assert.equal(slot0.exists, true)
  assert.equal(slot0.source, 'local')
  assert.equal(await (await guestMgr.loadFromSlot(0)).blob.text(), 'LEGACY-LOCAL-SLOT-0')

  const imported = await guestMgr.importSlotFile(3, makeValidRzipState('IMPORTED-3'))
  assert.equal(imported.slot, 3)
  assert.equal(managerHasText(await guestMgr.quickLoadLatest(), 3), true)

  // Authed account does NOT auto-import legacy unscoped key
  const authedMgr = createSaveSlotsManager({
    getIdentity: () => ({ ...baseId, userId: 99 }),
    isAuthenticated: () => true,
    apiClient: createFakeCloudServer().api,
    storage,
    idbFactory: createMockIdb(),
  })
  await authedMgr.refreshSlots()
  assert.equal(authedMgr.slots.value.find((s) => s.slot === 0).exists, false)
  const foundLegacy = await authedMgr.findLegacyUnscopedSaves()
  assert.equal(foundLegacy.length, 1)
  assert.equal(foundLegacy[0].kind, 'localStorage')
})

function managerHasText(loaded, expectedSlot) {
  return loaded?.slot === expectedSlot
}

test('409 save_conflict keeps both local and cloud copies until user resolves choice', async () => {
  const cloud = createFakeCloudServer()
  cloud.rawSet(10, 1, { blob: new Blob(['CLOUD-V1']), revision: 1 })

  const manager = createSaveSlotsManager({
    getIdentity: () => makeBuildIdentity(10),
    isAuthenticated: () => true,
    apiClient: cloud.api,
    storage: createMockStorage(),
    idbFactory: createMockIdb(),
  })

  await manager.refreshSlots()
  // Another device updates cloud to rev 2 behind our back
  cloud.rawSet(10, 1, { blob: new Blob(['CLOUD-V2-REMOTE']), revision: 2 })

  const res = await manager.saveToSlot(1, { state: new Blob(['LOCAL-V2-MINE']) })
  assert.equal(res.conflict, true)
  assert.equal(res.source, 'conflict')
  assert.equal(manager.conflictList.value.length, 1)
  assert.equal(await cloud.getRow(10, 1).blob.text(), 'CLOUD-V2-REMOTE')
  assert.equal(await (await manager.loadFromSlot(1)).blob.text(), 'LOCAL-V2-MINE')

  // Choose keep local -> force overwrite cloud to rev 3
  const resolved = await manager.resolveConflict(1, 'local')
  assert.equal(resolved.ok, true)
  assert.equal(manager.conflictList.value.length, 0)
  assert.equal(await cloud.getRow(10, 1).blob.text(), 'LOCAL-V2-MINE')
  assert.equal(cloud.getRow(10, 1).row.revision, 3)

  // Create another conflict and choose keep cloud
  cloud.rawSet(10, 1, { blob: new Blob(['CLOUD-V4-WINNER']), revision: 4 })
  await manager.saveToSlot(1, { state: new Blob(['LOCAL-DISCARD']) })
  assert.equal(manager.conflictList.value.length, 1)
  await manager.resolveConflict(1, 'cloud')
  assert.equal(manager.conflictList.value.length, 0)
  assert.equal(await (await manager.loadFromSlot(1)).blob.text(), 'CLOUD-V4-WINNER')
})

test('offline save auto-syncs cleanly after reconnect, offline delete uses tombstone and never resurrects cloud', async () => {
  const cloud = createFakeCloudServer()
  let offline = false
  const wrappedApi = {
    ...cloud.api,
    async saveSlots(romId, buildId) {
      if (offline) throw Object.assign(new Error('网络断开'), { status: 0, code: 'network_error' })
      return cloud.api.saveSlots(romId, buildId)
    },
    async saveUpload(...args) {
      if (offline) throw Object.assign(new Error('网络断开'), { status: 0, code: 'network_error' })
      return cloud.api.saveUpload(...args)
    },
    async saveUploadMultipart(...args) {
      if (offline) throw Object.assign(new Error('网络断开'), { status: 0, code: 'network_error' })
      return cloud.api.saveUploadMultipart(...args)
    },
    async saveDelete(...args) {
      if (offline) throw Object.assign(new Error('网络断开'), { status: 0, code: 'network_error' })
      return cloud.api.saveDelete(...args)
    },
  }

  const manager = createSaveSlotsManager({
    getIdentity: () => makeBuildIdentity(10),
    isAuthenticated: () => true,
    apiClient: wrappedApi,
    storage: createMockStorage(),
    idbFactory: createMockIdb(),
  })

  // Seed slot 2 in cloud first
  await manager.saveToSlot(2, { state: new Blob(['CLOUD-SLOT2']) })

  // Go offline: save slot 1 and delete slot 2
  offline = true
  const offSave = await manager.saveToSlot(1, { state: new Blob(['OFFLINE-SLOT1']) })
  assert.equal(offSave.source, 'local')
  assert.equal(offSave.pendingSync, true)
  const offDel = await manager.deleteSlot(2)
  assert.equal(offDel.pendingDelete, true)
  assert.equal(manager.slots.value.find((s) => s.slot === 2).pendingDelete, true)
  assert.equal(manager.slots.value.find((s) => s.slot === 2).exists, false)

  // Reconnect and sync
  offline = false
  const syncRes = await manager.syncPendingSlots()
  assert.equal(syncRes.synced, 2)
  assert.equal(syncRes.conflicts, 0)
  assert.equal(await cloud.getRow(10, 1).blob.text(), 'OFFLINE-SLOT1')
  assert.ok(cloud.getRow(10, 2).row.deletedAt)
  assert.equal(manager.slots.value.find((s) => s.slot === 1).source, 'cloud')
  assert.equal(manager.slots.value.find((s) => s.slot === 2).exists, false)
})

test('loadSram checks cloud revision first and pauses auto-overwrite when stale local SRAM conflicts', async () => {
  const cloud = createFakeCloudServer()
  const storage = createMockStorage()
  const idb = createMockIdb()
  const manager = createSaveSlotsManager({
    getIdentity: () => makeBuildIdentity(10),
    isAuthenticated: () => true,
    apiClient: cloud.api,
    storage,
    idbFactory: idb,
  })

  // Seed stale local pendingSync SRAM based on rev 1 with clock skewed 5 min ahead
  const key = '10:41:core-fp-41:manifest-sha-41:-1'
  idb._store.set(key, {
    key,
    slot: SRAM_SLOT,
    bytes: new Uint8Array(Buffer.from('LOCAL-STALE-SRAM')),
    size: 16,
    updatedAt: Date.now() + 300_000,
    baseRevision: 1,
    cloudRevision: 1,
    pendingSync: true,
    pendingDelete: false,
  })
  // Cloud has newer rev 2
  cloud.rawSet(10, SRAM_SLOT, { blob: new Blob(['CLOUD-NEW-2H']), revision: 2, updatedAt: Date.now() })

  const loaded = await manager.loadSram()
  assert.equal(await loaded.text(), 'CLOUD-NEW-2H')
  assert.equal(manager.sramGuard.value.active, true)
  assert.equal(manager.conflictList.value.length, 1)

  // Periodic sync must NOT overwrite cloud SRAM while guard is active
  const synced = await manager.syncSramIfChanged(Buffer.from('LOCAL-STALE-SRAM'))
  assert.equal(synced, false)
  assert.equal(await cloud.getRow(10, SRAM_SLOT).blob.text(), 'CLOUD-NEW-2H')
})

test('loading an older save state guards cloud SRAM from silent 30s overwrite', async () => {
  const cloud = createFakeCloudServer()
  cloud.rawSet(10, SRAM_SLOT, { blob: new Blob(['CLOUD-10H-SRAM']), revision: 1 })
  cloud.rawSet(10, 1, { blob: new Blob(['OLD-2H-STATE']), revision: 1 })

  const manager = createSaveSlotsManager({
    getIdentity: () => makeBuildIdentity(10),
    isAuthenticated: () => true,
    apiClient: cloud.api,
    storage: createMockStorage(),
    idbFactory: createMockIdb(),
  })

  await manager.refreshSlots()
  await manager.loadSram()
  manager.markStateLoaded(1)
  assert.equal(manager.sramGuard.value.active, true)

  const wrote = await manager.syncSramIfChanged(Buffer.from('ROLLBACK-2H-SRAM'))
  assert.equal(wrote, false)
  assert.equal(await cloud.getRow(10, SRAM_SLOT).blob.text(), 'CLOUD-10H-SRAM')

  // Rejecting guard clears dirty buffer and keeps cloud untouched
  manager.rejectSramOverwrite()
  assert.equal(manager.sramGuard.value.active, false)
  assert.equal(await cloud.getRow(10, SRAM_SLOT).blob.text(), 'CLOUD-10H-SRAM')
})

test('concurrent saveToSlot and save-vs-delete are serialized per slot without resurrection', async () => {
  const cloud = createFakeCloudServer()
  const slowApi = {
    ...cloud.api,
    async saveUpload(romId, buildId, blob, slot, opts) {
      const text = await blob.text()
      if (text === 'S1-OLD') await new Promise((r) => setTimeout(r, 60))
      else await new Promise((r) => setTimeout(r, 5))
      return cloud.api.saveUpload(romId, buildId, blob, slot, opts)
    },
  }

  const manager = createSaveSlotsManager({
    getIdentity: () => makeBuildIdentity(10),
    isAuthenticated: () => true,
    apiClient: slowApi,
    storage: createMockStorage(),
    idbFactory: createMockIdb(),
  })

  const p1 = manager.saveToSlot(1, { state: new Blob(['S1-OLD']) })
  const p2 = manager.saveToSlot(1, { state: new Blob(['S2-NEW']) })
  await Promise.all([p1, p2])
  assert.equal(await cloud.getRow(10, 1).blob.text(), 'S2-NEW')

  const pSave = manager.saveToSlot(1, { state: new Blob(['S1-OLD']) })
  const pDel = manager.deleteSlot(1)
  await Promise.all([pSave, pDel])
  assert.ok(cloud.getRow(10, 1).row.deletedAt)
  assert.equal(manager.slots.value.find((s) => s.slot === 1).exists, false)
})

test('IndexedDB QuotaExceededError fails honestly offline and flags memoryOnly fallback readable', async () => {
  const quotaErr = Object.assign(new Error('QuotaExceededError'), { name: 'QuotaExceededError', code: 22 })
  const manager = createSaveSlotsManager({
    getIdentity: () => makeBuildIdentity('guest'),
    isAuthenticated: () => false,
    apiClient: {},
    storage: createMockStorage(),
    idbFactory: createMockIdb({ failPutError: quotaErr }),
  })

  await assert.rejects(
    () => manager.saveToSlot(1, { state: new Blob(['BIG-STATE']) }),
    /存储空间已满/,
  )
  // Memory fallback remains readable with memoryOnly marker so player can export immediately
  const slot1 = manager.slots.value.find((s) => s.slot === 1)
  assert.equal(slot1.exists, true)
  assert.equal(slot1.memoryOnly, true)
  const loaded = await manager.loadFromSlot(1)
  assert.equal(loaded.memoryOnly, true)
  assert.equal(await loaded.blob.text(), 'BIG-STATE')
})

test('validateStateBytes and isValidPngBytes reject corrupted inputs and honor maxStateBytes', () => {
  assert.equal(validateStateBytes(Buffer.from('NOT A VALID RETROARCH STATE FILE!!'), 1024).valid, false)
  assert.equal(validateStateBytes(Buffer.from(''), 1024).valid, false)
  assert.equal(validateStateBytes(SAMPLE_PNG_BYTES, 1024 * 1024).valid, false)
  assert.equal(validateStateBytes(Buffer.from('#RZIPv1#short'), 1024).valid, false)
  assert.equal(validateStateBytes(Buffer.alloc(2048, 1), 1024).valid, false)
  assert.equal(validateStateBytes(Buffer.from('#RZIPv1#\x01\x00\x00\x00\x00\x00\x00\x00\x20\x00\x00\x00abcd'), 1024).valid, true)

  assert.equal(isValidPngBytes(SAMPLE_PNG_BYTES), true)
  assert.equal(isValidPngBytes(Buffer.from('\x89PNG\r\n\x1a\nGARBAGE')), false)
})

test('cloud deletion clears clean local cache instead of resurrecting stale slot', async () => {
  const cloud = createFakeCloudServer()
  const storage = createMockStorage()
  const idb = createMockIdb()
  const manager = createSaveSlotsManager({
    getIdentity: () => makeBuildIdentity(10),
    isAuthenticated: () => true,
    apiClient: cloud.api,
    storage,
    idbFactory: idb,
  })

  await manager.saveToSlot(1, { state: new Blob(['SYNCED-OLD']) })
  // Simulate deletion on another device (cloud tombstones or removes row)
  cloud.rawSet(10, 1, { blob: null, revision: 2, deletedAt: Date.now() })
  await manager.refreshSlots()
  assert.equal(manager.slots.value.find((s) => s.slot === 1).exists, false)
  assert.equal(await manager.loadFromSlot(1), null)
})

test('loadOtherVersionSaves filters out current build from savesMine response', async () => {
  const apiClient = {
    async savesMine() {
      return {
        saves: [
          { id: 1, romId: 7, romBuildId: 41, slot: 1, size: 100 },
          { id: 2, romId: 7, romBuildId: 40, slot: 2, size: 200, coreName: 'fceumm' },
        ],
        total: 2,
        page: 1,
        limit: 50,
        hasMore: false,
      }
    },
  }
  const manager = createSaveSlotsManager({
    getIdentity: () => makeBuildIdentity(10),
    isAuthenticated: () => true,
    apiClient,
    storage: createMockStorage(),
    idbFactory: createMockIdb(),
  })

  const others = await manager.loadOtherVersionSaves()
  assert.equal(others.length, 1)
  assert.equal(others[0].romBuildId, 40)
})

test('two tabs sharing IndexedDB still detect 409 conflict and offline authed users still see synced local cache', async () => {
  const sharedStorage = createMockStorage()
  const sharedIdb = createMockIdb()
  const cloud = createFakeCloudServer()

  const tabA = createSaveSlotsManager({
    getIdentity: () => makeBuildIdentity(10),
    isAuthenticated: () => true,
    apiClient: cloud.api,
    storage: sharedStorage,
    idbFactory: sharedIdb,
  })
  const tabB = createSaveSlotsManager({
    getIdentity: () => makeBuildIdentity(10),
    isAuthenticated: () => true,
    apiClient: cloud.api,
    storage: sharedStorage,
    idbFactory: sharedIdb,
  })

  await tabA.refreshSlots()
  await tabB.refreshSlots()

  // Tab A saves slot 1 (rev 1) into cloud AND shared IDB
  const resA = await tabA.saveToSlot(1, { state: new Blob(['TAB-A-V1']) })
  assert.equal(resA.source, 'cloud')

  // Tab B still holds baseRevision 0 and must trigger 409 conflict instead of adopting Tab A's IDB cloudRevision
  const resB = await tabB.saveToSlot(1, { state: new Blob(['TAB-B-V1']) })
  assert.equal(resB.conflict, true)
  assert.equal(resB.source, 'conflict')
  assert.equal(await cloud.getRow(10, 1).blob.text(), 'TAB-A-V1')

  // Offline authed tab A must still see its synced local cache
  const offlineTab = createSaveSlotsManager({
    getIdentity: () => makeBuildIdentity(10),
    isAuthenticated: () => true,
    apiClient: {
      async saveSlots() {
        throw Object.assign(new Error('offline'), { status: 0, code: 'network_error' })
      },
    },
    storage: sharedStorage,
    idbFactory: sharedIdb,
  })
  await tabA.saveToSlot(2, { state: new Blob(['SYNCED-FOR-OFFLINE']) })
  await offlineTab.refreshSlots()
  const slot2 = offlineTab.slots.value.find((s) => s.slot === 2)
  assert.equal(slot2.exists, true)
  assert.equal(slot2.source, 'local')
})
