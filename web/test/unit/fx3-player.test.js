import assert from 'node:assert/strict'
import test from 'node:test'
import { ref } from 'vue'

import { usePlayerLoading } from '../../src/composables/usePlayerLoading.js'
import { buildEmulatorOptions } from '../../src/composables/nostalgist.js'
import { useEmulator } from '../../src/composables/useEmulator.js'
import { createSaveSlotsManager } from '../../src/composables/useSaveSlots.js'
import { usePlayerRoom } from '../../src/composables/usePlayerRoom.js'
import { activeToasts, dismissToast } from '../../src/composables/useDialog.js'
import { api } from '../../src/api/client.js'

function fakeCanvas({ toBlobResult = null } = {}) {
  const classes = new Set()
  return {
    style: {},
    isConnected: true,
    classList: {
      add: (c) => classes.add(c),
      contains: (c) => classes.has(c),
    },
    setAttribute() {},
    focus() {},
    remove() { this.isConnected = false },
    toBlob(cb) {
      cb(toBlobResult)
    },
  }
}

test('usePlayerLoading clears ROM 100% when switching to boot and prioritizes core-wasm progress', () => {
  const lp = usePlayerLoading()
  lp.setStage('rom')
  lp.reportProgress({
    stage: 'rom',
    url: '/api/rom-builds/1/file/demo.nes',
    loaded: 24576,
    total: 24576,
    percent: 100,
  })
  assert.equal(lp.percent.value, 100)
  assert.match(lp.detailText.value, /24/)

  // Stage transitions to boot after ROM download completes -> must NOT show ROM 100%
  lp.setStage('boot')
  assert.equal(lp.percent.value, null)
  assert.equal(lp.detailText.value, '')
  assert.equal(lp.stageLabel.value, '正在启动游戏…')

  // Core downloads start: core-wasm at 42% must stay visible even if core-js hits 100%
  lp.reportProgress({
    stage: 'core-wasm',
    url: '/api/cores/fp/sha/fceumm.wasm',
    loaded: 420_000,
    total: 1_000_000,
    percent: 42,
  })
  assert.equal(lp.stage.value, 'core-wasm')
  assert.equal(lp.percent.value, 42)
  assert.equal(lp.stageLabel.value, '正在下载模拟器…')

  lp.reportProgress({
    stage: 'core-js',
    url: '/api/cores/fp/sha/fceumm.js',
    loaded: 120_000,
    total: 120_000,
    percent: 100,
  })
  assert.equal(lp.stage.value, 'core-wasm')
  assert.equal(lp.percent.value, 42)
})

test('buildEmulatorOptions emits initial core progress event before assetFetcher resolves', async () => {
  const events = []
  let resolveFetch
  const pending = new Promise((res) => { resolveFetch = res })
  const opts = buildEmulatorOptions({
    core: 'fceumm',
    rom: { fileName: 'a.nes', fileContent: new Blob([new Uint8Array([1])]) },
    coreJsUrl: '/api/cores/fp/s1/fceumm.js',
    coreWasmUrl: '/api/cores/fp/s2/fceumm.wasm',
    assetFetcher: () => pending,
    onProgress: (info) => events.push(info),
  })

  const jsPromise = opts.resolveCoreJs()
  const wasmPromise = opts.resolveCoreWasm()
  assert.deepEqual(
    events.map((e) => ({ stage: e.stage, url: e.url, percent: e.percent })),
    [
      { stage: 'core-js', url: '/api/cores/fp/s1/fceumm.js', percent: null },
      { stage: 'core-wasm', url: '/api/cores/fp/s2/fceumm.wasm', percent: null },
    ],
  )
  resolveFetch(new Blob([new Uint8Array([0])]))
  await Promise.all([jsPromise, wasmPromise])
})

test('useEmulator saveStateBundle prefers RetroArch software thumbnail and falls back to rAF canvas capture', async () => {
  const livePng = new Blob([new Uint8Array([0x89, 0x50, 0x4e, 0x47, 1, 2, 3])], { type: 'image/png' })
  const raPng = new Blob([new Uint8Array([0x89, 0x50, 0x4e, 0x47, 9, 9, 9])], { type: 'image/png' })
  const stateBlob = new Blob([new Uint8Array([1, 2, 3, 4])])
  const origRaf = globalThis.requestAnimationFrame
  let rafCalled = 0
  globalThis.requestAnimationFrame = (cb) => { rafCalled += 1; cb(); return rafCalled }
  try {
    const canvasWithBlob = fakeCanvas({ toBlobResult: livePng })
    const ctrl1 = useEmulator({
      documentRef: { createElement: () => fakeCanvas() },
      navigatorRef: {},
      prepare: async () => ({
        getCanvas: () => canvasWithBlob,
        async start() {},
        async exit() {},
        async saveState() {
          return { state: stateBlob, thumbnail: raPng }
        },
      }),
      registerBeforeUnmount: () => {},
    })
    ctrl1.wrapperRef.value = { append() {} }
    await ctrl1.boot({ core: 'fceumm', rom: 'a.nes' })
    const b1 = await ctrl1.saveStateBundle()
    assert.equal(b1.thumbnail, raPng)
    await ctrl1.destroy()

    const ctrl2 = useEmulator({
      documentRef: { createElement: () => fakeCanvas() },
      navigatorRef: {},
      prepare: async () => ({
        getCanvas: () => canvasWithBlob,
        async start() {},
        async exit() {},
        async saveState() {
          return { state: stateBlob, thumbnail: null }
        },
      }),
      registerBeforeUnmount: () => {},
    })
    ctrl2.wrapperRef.value = { append() {} }
    await ctrl2.boot({ core: 'fceumm', rom: 'a.nes' })
    const b2 = await ctrl2.saveStateBundle()
    assert.equal(b2.thumbnail, livePng)
    assert.ok(rafCalled >= 1, 'canvas fallback must run inside requestAnimationFrame')
    await ctrl2.destroy()
  } finally {
    globalThis.requestAnimationFrame = origRaf
  }
})

test('useEmulator loadState waits multiple animation frames while paused before re-pausing', async () => {
  const events = []
  const origRaf = globalThis.requestAnimationFrame
  let rafCount = 0
  globalThis.requestAnimationFrame = (cb) => {
    rafCount += 1
    events.push(`raf:${rafCount}`)
    cb()
    return rafCount
  }
  try {
    const canvas = fakeCanvas()
    const ctrl = useEmulator({
      documentRef: { createElement: () => fakeCanvas() },
      navigatorRef: {},
      prepare: async () => ({
        getCanvas: () => canvas,
        async start() {},
        async exit() {},
        pause() { events.push('pause') },
        resume() { events.push('resume') },
        async loadState() { events.push('loadState') },
      }),
      registerBeforeUnmount: () => {},
    })
    ctrl.wrapperRef.value = { append() {} }
    await ctrl.boot({ core: 'fceumm', rom: 'a.nes' })
    ctrl.pause()
    events.length = 0
    await ctrl.loadState(new Blob([new Uint8Array([1])]))
    assert.equal(events[0], 'loadState')
    assert.equal(events[1], 'resume')
    assert.equal(events.at(-1), 'pause')
    assert.ok(rafCount >= 3, `expected >= 3 rAF ticks, got ${rafCount}`)
    assert.equal(ctrl.isPaused.value, true)
    await ctrl.destroy()
  } finally {
    globalThis.requestAnimationFrame = origRaf
  }
})

test('saveDelete always sends baseRevision or force=1 across direct delete, offline replay, conflict, and other saves', async () => {
  const deleteCalls = []
  let online = true
  const mockApi = {
    async saveSlots() {
      if (!online) throw Object.assign(new Error('offline'), { status: 0, code: 'network_error' })
      return {
        slots: [{ slot: 1, exists: true, size: 64, revision: 3, updatedAt: Date.now() }],
        sram: null,
      }
    },
    async saveDelete(romId, buildId, slot, opts) {
      deleteCalls.push({ romId, buildId, slot, opts })
      if (!online) throw Object.assign(new Error('offline'), { status: 0, code: 'network_error' })
      return { ok: true, revision: 4, deletedAt: new Date().toISOString() }
    },
    async savesMine() {
      return { saves: [] }
    },
  }
  const store = new Map()
  const mockIdb = {
    open() {
      const req = {
        result: {
          objectStoreNames: { contains: () => true },
          createObjectStore() {},
          transaction() {
            const tx = {
              oncomplete: null,
              onerror: null,
              onabort: null,
              objectStore() {
                return {
                  get(key) {
                    const r = { result: undefined, onsuccess: null, onerror: null }
                    queueMicrotask(() => { r.result = store.get(key) ?? undefined; r.onsuccess?.() })
                    return r
                  },
                  put(record) {
                    queueMicrotask(() => { store.set(record.key, record); tx.oncomplete?.() })
                  },
                  delete(key) {
                    queueMicrotask(() => { store.delete(key); tx.oncomplete?.() })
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
  const manager = createSaveSlotsManager({
    getIdentity: () => ({
      userId: 1,
      romId: 7,
      buildId: 41,
      coreArtifactFingerprint: 'fp',
      contentManifestSha256: 'sha',
    }),
    isAuthenticated: () => true,
    getMaxStateBytes: () => 1024 * 1024,
    apiClient: mockApi,
    idbFactory: mockIdb,
  })

  // 1) Direct delete before refreshSlots still sends integer baseRevision=0
  await manager.deleteSlot(2)
  assert.deepEqual(deleteCalls.at(-1).opts, { baseRevision: 0 })

  // 2) Refresh primes revision=3; offline delete stores baseRevision=3 and replays on reconnect
  await manager.refreshSlots({ skipAutoSync: true })
  online = false
  const offRes = await manager.deleteSlot(1)
  assert.equal(offRes.pendingDelete, true)
  online = true
  await manager.syncPendingSlots()
  assert.deepEqual(deleteCalls.at(-1).opts, { baseRevision: 3 })

  // 3) Conflict resolution with missing cloudMeta.revision sends force: true
  manager.conflicts.value = {
    1: {
      slot: 1,
      kind: 'delete',
      localRecord: null,
      cloudMeta: {},
      errorMessage: 'conflict',
    },
  }
  await manager.resolveConflict(1, 'local')
  assert.deepEqual(deleteCalls.at(-1).opts, { force: true })

  // 4) deleteOtherSave with missing revision sends force: true
  await manager.deleteOtherSave({ romId: 7, romBuildId: 39, slot: 2, revision: null })
  assert.deepEqual(deleteCalls.at(-1).opts, { force: true })

  // 5) 409 save_conflict during online delete persists pendingDelete so refreshSlots keeps the conflict card
  let cloudRev = 5
  mockApi.saveSlots = async () => ({
    slots: [{ slot: 3, exists: true, size: 64, revision: cloudRev, updatedAt: Date.now() }],
    sram: null,
  })
  await manager.refreshSlots({ skipAutoSync: true })
  cloudRev = 6 // external update bumps revision before our delete arrives
  mockApi.saveDelete = async (romId, buildId, slot, opts) => {
    deleteCalls.push({ romId, buildId, slot, opts })
    if (opts?.baseRevision !== cloudRev && !opts?.force) {
      const err = new Error('conflict')
      err.status = 409
      err.code = 'save_conflict'
      err.data = { code: 'save_conflict', current: { revision: cloudRev, updatedAt: Date.now(), size: 64 } }
      throw err
    }
    return { ok: true, revision: cloudRev + 1, deletedAt: new Date().toISOString() }
  }
  const conflictDelRes = await manager.deleteSlot(3)
  assert.equal(conflictDelRes.conflict, true)
  assert.ok(manager.conflicts.value[3], 'conflict card for slot 3 must survive refreshSlots()')
  assert.equal(manager.conflicts.value[3].kind, 'delete')
  await manager.resolveConflict(3, 'local')
  assert.deepEqual(deleteCalls.at(-1).opts, { baseRevision: 6 })
  assert.equal(manager.conflicts.value[3], undefined)
})

test('api.saveDelete encodes baseRevision and force=1 in request URL', async () => {
  const seen = []
  const origFetch = globalThis.fetch
  globalThis.fetch = async (url, init) => {
    seen.push({ url, method: init?.method })
    return new Response(JSON.stringify({ ok: true, revision: 1 }), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    })
  }
  try {
    await api.saveDelete(7, 41, 0, { baseRevision: 0 })
    await api.saveDelete(7, 41, 1, { force: true })
    assert.equal(seen[0].method, 'DELETE')
    assert.equal(seen[0].url, '/api/saves/7?buildId=41&slot=0&baseRevision=0')
    assert.equal(seen[1].url, '/api/saves/7?buildId=41&slot=1&force=1')
  } finally {
    globalThis.fetch = origFetch
  }
})

test('usePlayerRoom.startSoloCoopRoom promotes host before router.replace and reports reboot failure', async () => {
  const origRoomCreate = api.roomCreate
  const origWs = globalThis.WebSocket
  const origLocation = globalThis.location
  const origDocument = globalThis.document
  const events = []
  const savedStateBlob = new Blob([new Uint8Array([10, 20, 30, 40])])
  const route = { path: '/play/7', fullPath: '/play/7', query: {} }
  const router = {
    async replace(loc) {
      events.push({
        type: 'router.replace',
        loc,
        isHostDuringNav: room.signalMe.value?.isHost === true,
        isRoomModeDuringNav: room.isRoomMode.value,
      })
      route.query = { ...(loc.query || {}) }
    },
  }
  const rebootCalls = []
  const room = usePlayerRoom({
    route,
    router,
    playerInstanceId: 1,
    authUser: ref({ id: 1, username: 'host' }),
    isAuthed: ref(true),
    romMeta: ref({ id: 7, platform: 'nes' }),
    rom: ref({ fileName: 'demo.nes' }),
    biosReady: ref(true),
    initialSram: ref(null),
    booted: ref(true),
    isArcade: ref(false),
    portalRef: ref({
      captureCoverBlob: async () => new Blob([new Uint8Array([1])]),
      saveState: async () => savedStateBlob,
      reboot: async (opts) => {
        rebootCalls.push(opts)
        throw new Error('reboot boom')
      },
      canvas: null,
    }),
    remoteVideoRef: ref(null),
    audioVolume: ref(100),
    mapping: ref({ keyboard: {} }),
    player2KeyMap: ref({}),
    retroarchConfig: ref({}),
    blockingOverlayOpen: ref(false),
    fatalError: ref(null),
    showRoom: ref(false),
    displayName: ref('测试游戏'),
    netplayEnabled: ref(true),
    dispatchMappedKey: () => {},
    startMappedPulse: () => {},
    releaseMappedPulses: () => {},
    clearGuestControlLocks: () => {},
    flushProgressBeforeExit: async () => {},
    openShareCard: () => events.push({ type: 'openShareCard' }),
    showLocalToast: () => {},
    isUnmounted: () => false,
  })

  globalThis.location = { protocol: 'http:', host: '127.0.0.1:3000', origin: 'http://127.0.0.1:3000' }
  globalThis.document = { addEventListener() {}, removeEventListener() {} }
  globalThis.WebSocket = class FakeWebSocket {
    constructor() { this.readyState = 1 }
    send() {}
    close() {}
  }
  api.roomCreate = async () => ({
    id: 1,
    code: 'PROMO1',
    name: 'host 的 测试游戏',
    romId: 7,
    isPublic: true,
    allowPlay: true,
    hasPassword: false,
  })
  const clearAllToasts = () => {
    for (const t of [...activeToasts]) dismissToast(t.id)
  }
  try {
    clearAllToasts()
    await room.startSoloCoopRoom()
    const navEvt = events.find((e) => e.type === 'router.replace')
    assert.ok(navEvt, 'expected router.replace to be called')
    assert.equal(navEvt.isHostDuringNav, true, 'signalMe.isHost must be true BEFORE router.replace')
    assert.equal(navEvt.isRoomModeDuringNav, true)
    assert.equal(rebootCalls.length, 1)
    assert.equal(rebootCalls[0].state, savedStateBlob)
    assert.ok(
      activeToasts.some((t) => t.type === 'error' && /进度|重启/.test(t.message)),
      'expected reboot error toast to be surfaced instead of silently swallowed',
    )
    room.disposeRoom()
  } finally {
    api.roomCreate = origRoomCreate
    globalThis.WebSocket = origWs
    if (origLocation === undefined) delete globalThis.location
    else globalThis.location = origLocation
    if (origDocument === undefined) delete globalThis.document
    else globalThis.document = origDocument
    clearAllToasts()
  }
})
