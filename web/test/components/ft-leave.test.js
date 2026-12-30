import { flushPromises, mount } from '@vue/test-utils'
import { createMemoryHistory, createRouter } from 'vue-router'
import { defineComponent, nextTick, ref } from 'vue'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'

const state = vi.hoisted(() => ({
  api: {
    romDetail: vi.fn(),
    romVersions: vi.fn(),
    romBuild: vi.fn(),
    roomJoin: vi.fn(),
    roomClose: vi.fn(),
    roomCreate: vi.fn(),
    saveSlots: vi.fn(),
    savesMine: vi.fn(),
    saveLoad: vi.fn(),
    saveUpload: vi.fn(),
    saveUploadMultipart: vi.fn(),
    saveThumbnailUpload: vi.fn(),
    saveDelete: vi.fn(),
  },
  signalInstances: [],
  flushSpy: vi.fn(async () => {}),
  authUser: null,
  isAuthed: null,
  authLoading: null,
  settings: null,
}))

vi.mock('../../src/api/client.js', () => ({
  api: state.api,
  formatApiError: (err, fallback = '操作失败') => err?.message || fallback,
  defaultCodeForStatus: (s) => (s >= 500 ? 'internal' : 'request_failed'),
  localizeApiError: (_s, raw) => raw || '请求失败',
  onAuthExpired: () => () => {},
}))

vi.mock('../../src/composables/useAuth.js', () => ({
  useAuth: () => ({
    user: state.authUser,
    isAuthed: state.isAuthed,
    loading: state.authLoading,
  }),
}))

vi.mock('../../src/composables/useSettings.js', () => ({
  useSettings: () => ({
    settings: state.settings,
  }),
}))

vi.mock('../../src/composables/useGamepads.js', () => ({
  useGamepads: () => {},
}))

vi.mock('../../src/composables/useRecentPlays.js', () => ({
  useRecentPlays: () => ({ recordRecentPlay: vi.fn() }),
}))

vi.mock('../../src/composables/nostalgist.js', () => ({
  createArtifactGenerationGuard: () => {
    let gen = 0
    return {
      begin: () => ++gen,
      invalidate: () => { gen += 1 },
      isCurrent: (v) => v === gen,
    }
  },
  resolveBuildArtifacts: async () => ({
    rom: [{ fileName: 'game.nes', fileContent: new Uint8Array([1]) }],
    bios: [],
  }),
}))

vi.mock('../../src/composables/usePlayerSaves.js', () => ({
  usePlayerSaves: () => ({
    saveManager: {
      slots: ref([]),
      sramInfo: ref({ exists: false }),
      activeManualSlot: ref(1),
      autoSaveOnExit: ref(true),
      loading: ref(false),
      loadError: ref(''),
      conflicts: ref({}),
      pendingCount: ref(0),
      syncingPending: ref(false),
      sramGuard: ref(null),
      otherVersionSaves: ref([]),
      otherSavesLoading: ref(false),
      otherSavesError: ref(''),
      loadSram: async () => null,
      refreshSlots: async () => {},
      loadOtherVersionSaves: async () => {},
      setActiveManualSlot: () => {},
      setAutoSaveOnExit: () => {},
      syncSramIfChanged: async () => {},
      saveToSlot: async () => {},
    },
    busySaveSlot: ref(null),
    resumePrompt: ref(null),
    syncDirtySram: async () => false,
    captureCurrentStateBundle: async () => null,
    dismissResumePrompt: () => {},
    checkResumePromptOnBoot: () => {},
    onResumeLastProgress: () => {},
    offerLegacySaveImport: () => {},
    toggleSaveDrawer: () => {},
    onSaveToSlot: () => {},
    onLoadFromSlot: () => {},
    onQuickLoad: () => {},
    onDeleteSlot: () => {},
    onExportSlot: () => {},
    onImportSlotFile: () => {},
    onResolveConflict: () => {},
    onSyncPendingSlots: () => {},
    onAcceptSramOverwrite: () => {},
    onRejectSramOverwrite: () => {},
    onExportOtherSave: () => {},
    onDeleteOtherSave: () => {},
    flushProgressBeforeExit: (...args) => state.flushSpy(...args),
    onVisibilityHidden: () => {},
    onPageHide: () => {},
    resetForRomChange: () => {},
  }),
}))

vi.mock('../../src/composables/useRoomSignal.js', () => ({
  useRoomSignal: () => {
    const handlers = new Map()
    const connected = ref(false)
    const inst = {
      connected,
      on: (evt, fn) => {
        if (!handlers.has(evt)) handlers.set(evt, new Set())
        handlers.get(evt).add(fn)
        return () => handlers.get(evt)?.delete(fn)
      },
      emit: (evt, payload) => {
        for (const fn of handlers.get(evt) || []) fn(payload)
      },
      setTicket: vi.fn(),
      connect: vi.fn(() => { connected.value = true }),
      close: vi.fn((opts) => {
        inst.closeCalls.push(opts)
        connected.value = false
      }),
      sendLeave: vi.fn(),
      sendChat: vi.fn(),
      sendOffer: vi.fn(),
      sendAnswer: vi.fn(),
      sendIce: vi.fn(),
      assignP2: vi.fn(),
      claimP2: vi.fn(),
      releaseP2: vi.fn(),
      closeCalls: [],
    }
    state.signalInstances.push(inst)
    return inst
  },
}))

vi.mock('../../src/composables/useWebRTC.js', () => ({
  useWebRTC: () => ({
    setIceServers: vi.fn(),
    updateViewerCount: vi.fn(),
    startCall: vi.fn(async () => true),
    handleOffer: vi.fn(async () => {}),
    handleAnswer: vi.fn(async () => {}),
    handleIce: vi.fn(async () => {}),
    closePeer: vi.fn(),
    close: vi.fn(),
    sendData: vi.fn(),
    sendInputState: vi.fn(),
    sendControlPulse: vi.fn(),
  }),
}))

import Player from '../../src/views/Player.vue'
import DialogHost from '../../src/components/DialogHost.vue'
import ToastHost from '../../src/components/ToastHost.vue'
import { clearAllToasts, resetDialogsForTest } from '../../src/composables/useDialog.js'

const DummyView = defineComponent({ template: '<div data-testid="dummy-view">dummy</div>' })

const sampleBuild = {
  id: 11,
  contentManifestSha256: 'manifest-1',
  archives: [{ fileName: 'game.nes', url: '/game.nes' }],
  core: {
    name: 'fceumm',
    version: '1.0.0',
    artifactFingerprint: 'core-1',
    jsUrl: '/fceumm.js',
    wasmUrl: '/fceumm.wasm',
    bios: [],
  },
}

const sampleRom = {
  id: 7,
  userId: 1,
  title: '魂斗罗',
  localizedTitle: { zh: '魂斗罗', en: 'Contra' },
  platform: 'nes',
  activeBuild: sampleBuild,
}

const sampleRoom = {
  code: 'ROOM42',
  roomCode: 'ROOM42',
  name: '测试房间',
  romId: 7,
  romUserId: 1,
  romTitle: '魂斗罗',
  localizedTitle: { zh: '魂斗罗', en: 'Contra' },
  romPlatform: 'nes',
  romBuildId: 11,
  coreName: 'fceumm',
  coreVersion: '1.0.0',
  coreArtifactFingerprint: 'core-1',
  allowPlay: true,
  romIsPublic: true,
}

let mountedWrappers = []

async function mountPlayerAt(url, { isHost = true, peers = null } = {}) {
  const router = createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/', name: 'Gallery', component: DummyView },
      { path: '/rooms', name: 'Rooms', component: DummyView },
      { path: '/play/:id', name: 'Player', component: Player, props: true },
    ],
  })
  await router.push('/rooms')
  await router.push(url)
  await router.isReady()

  const HostApp = defineComponent({
    components: { DialogHost, ToastHost },
    template: '<div><router-view /><DialogHost /><ToastHost /></div>',
  })

  const wrapper = mount(HostApp, {
    attachTo: document.body,
    global: {
      plugins: [router],
      stubs: {
        EmulatorPortal: defineComponent({
          name: 'EmulatorPortal',
          emits: ['booted'],
          mounted() {
            this.$emit('booted')
          },
          methods: {
            captureCoverBlob: async () => null,
            saveState: async () => new Blob([new Uint8Array([1])]),
            extractSram: () => null,
            reboot: async () => {},
          },
          template: '<canvas class="portal-canvas" tabindex="0"></canvas>',
        }),
        RoomPanel: true,
        SaveDrawer: true,
        ControlPopover: true,
        KeymapHintOverlay: true,
        InputSettings: true,
        ShareCardDialog: true,
        VirtualGamepad: true,
      },
    },
  })

  mountedWrappers.push(wrapper)
  await flushPromises()
  const sig = state.signalInstances.at(-1) || null
  if (sig && url.includes('room=')) {
    const defaultPeers = isHost
      ? [{ id: 'host-1', username: 'alice', isHost: true }]
      : [
          { id: 'host-1', username: 'alice', isHost: true },
          { id: 'guest-1', username: 'bob', isHost: false },
        ]
    sig.emit('welcome', {
      peerId: isHost ? 'host-1' : 'guest-1',
      isHost,
      peers: peers || defaultPeers,
      chat: [],
      iceServers: [],
      allowPlay: true,
      p2PeerId: null,
    })
    await flushPromises()
  }
  return { wrapper, router, sig }
}

beforeEach(() => {
  vi.clearAllMocks()
  resetDialogsForTest()
  clearAllToasts()
  if (typeof sessionStorage?.clear === 'function') sessionStorage.clear()
  if (typeof localStorage?.clear === 'function') localStorage.clear()
  state.signalInstances = []
  state.authUser = ref({ id: 1, username: 'alice', role: 'user' })
  state.isAuthed = ref(true)
  state.authLoading = ref(false)
  state.settings = ref({ netplayEnabled: true, guestPlayEnabled: true })
  state.api.romDetail.mockResolvedValue(sampleRom)
  state.api.romVersions.mockResolvedValue({ versions: [sampleRom] })
  state.api.romBuild.mockResolvedValue({ build: sampleBuild })
  state.api.roomJoin.mockResolvedValue({ room: sampleRoom, ticket: 't-1' })
  state.api.roomClose.mockResolvedValue({ ok: true })
  state.api.roomCreate.mockResolvedValue({ ...sampleRoom, code: 'NEW999' })
  state.flushSpy.mockClear()
})

afterEach(() => {
  for (const w of mountedWrappers) {
    try { w.unmount() } catch {}
  }
  mountedWrappers = []
  resetDialogsForTest()
  clearAllToasts()
  document.body.innerHTML = ''
})

describe('ft-leave host room exit flow', () => {
  test('host with 2 friends gets 3-option dialog with affected count, default focus on cancel, and Esc cancels cleanly', async () => {
    const { wrapper, router, sig } = await mountPlayerAt('/play/7?room=ROOM42', {
      isHost: true,
      peers: [
        { id: 'host-1', username: 'alice', isHost: true },
        { id: 'g1', username: 'bob', isHost: false },
        { id: 'g2', username: 'carol', isHost: false },
      ],
    })

    await wrapper.get('.player-bar button[aria-label="返回"]').trigger('click')
    await flushPromises()

    const dialog = document.querySelector('[data-testid="global-dialog"]')
    expect(dialog).not.toBeNull()
    expect(dialog.textContent).toContain('2 位朋友')
    expect(dialog.textContent).toContain('10 分钟')
    expect(dialog.textContent).toContain('我当房主的房间')
    expect(document.querySelector('[data-testid="global-dialog-secondary"]').textContent.trim()).toBe('关闭房间')
    expect(document.querySelector('[data-testid="global-dialog-confirm"]').textContent.trim()).toBe('暂时离开')
    expect(document.querySelector('[data-testid="global-dialog-cancel"]').textContent.trim()).toBe('取消')
    expect(document.activeElement).toBe(document.querySelector('[data-testid="global-dialog-cancel"]'))

    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    await flushPromises()

    expect(document.querySelector('[data-testid="global-dialog"]')).toBeNull()
    expect(router.currentRoute.value.fullPath).toBe('/play/7?room=ROOM42')
    expect(state.flushSpy).not.toHaveBeenCalled()
    expect(state.api.roomClose).not.toHaveBeenCalled()
    expect(sig.closeCalls).toHaveLength(0)

    wrapper.unmount()
  })

  test('host alone gets concise copy without friend count warning', async () => {
    const { wrapper } = await mountPlayerAt('/play/7?room=ROOM42', { isHost: true })

    await wrapper.get('.player-bar button[aria-label="返回"]').trigger('click')
    await flushPromises()

    const dialog = document.querySelector('[data-testid="global-dialog"]')
    expect(dialog.textContent).toContain('10 分钟')
    expect(dialog.textContent).toContain('我当房主的房间')
    expect(dialog.textContent).not.toContain('0 位朋友')
    expect(dialog.textContent).not.toContain('会影响')

    wrapper.unmount()
  })

  test('host pressing Escape opens single 3-option dialog directly (no double modal)', async () => {
    await mountPlayerAt('/play/7?room=ROOM42', { isHost: true })

    // First Esc closes auto-opened KeymapHintOverlay, second closes RoomPanel
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    await nextTick()
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    await nextTick()
    expect(document.querySelector('[data-testid="global-dialog"]')).toBeNull()

    // Third Esc opens the 3-option host leave dialog directly
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    await flushPromises()
    expect(document.querySelector('[data-testid="global-dialog-secondary"]')?.textContent.trim()).toBe('关闭房间')

    // Fourth Esc cancels without opening a second dialog
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    await flushPromises()
    expect(document.querySelector('[data-testid="global-dialog"]')).toBeNull()
  })

  test('host choosing 暂时离开 saves progress first, sends leave, does not close room, navigates to /rooms', async () => {
    const order = []
    state.flushSpy.mockImplementationOnce(async () => { order.push('flush') })
    const { wrapper, router, sig } = await mountPlayerAt('/play/7?room=ROOM42', { isHost: true })
    sig.close.mockImplementation((opts) => { order.push(`close:${opts?.sendLeave}`) })

    await wrapper.get('.player-bar button[aria-label="返回"]').trigger('click')
    await flushPromises()
    document.querySelector('[data-testid="global-dialog-confirm"]').click()
    await flushPromises()

    expect(order[0]).toBe('flush')
    expect(order[1]).toBe('close:true')
    expect(state.api.roomClose).not.toHaveBeenCalled()
    expect(router.currentRoute.value.path).toBe('/rooms')

    wrapper.unmount()
  })

  test('host choosing 关闭房间 saves progress first, calls roomClose, ignores own room-closed race, navigates to /rooms', async () => {
    const order = []
    state.flushSpy.mockImplementationOnce(async () => { order.push('flush') })
    const { wrapper, router, sig } = await mountPlayerAt('/play/7?room=ROOM42', { isHost: true })
    state.api.roomClose.mockImplementationOnce(async (code) => {
      order.push(`roomClose:${code}`)
      // Simulate server broadcasting room-closed before HTTP response returns
      sig.emit('room-closed', {})
      return { ok: true }
    })

    await wrapper.get('.player-bar button[aria-label="返回"]').trigger('click')
    await flushPromises()
    document.querySelector('[data-testid="global-dialog-secondary"]').click()
    await flushPromises()

    expect(order).toEqual(['flush', 'roomClose:ROOM42'])
    expect(router.currentRoute.value.path).toBe('/rooms')
    expect(document.body.textContent).not.toContain('这个房间已经结束啦')

    wrapper.unmount()
  })

  test('host choosing 关闭房间 when API fails shows error toast and stays in room', async () => {
    state.api.roomClose.mockRejectedValueOnce(new Error('关闭房间失败：网络异常'))
    const { wrapper, router, sig } = await mountPlayerAt('/play/7?room=ROOM42', { isHost: true })

    await wrapper.get('.player-bar button[aria-label="返回"]').trigger('click')
    await flushPromises()
    document.querySelector('[data-testid="global-dialog-secondary"]').click()
    await flushPromises()

    expect(state.api.roomClose).toHaveBeenCalledWith('ROOM42')
    expect(router.currentRoute.value.fullPath).toBe('/play/7?room=ROOM42')
    expect(document.querySelector('[data-testid="toast-error"]')?.textContent).toContain('关闭房间失败')
    expect(sig.closeCalls).toHaveLength(0)

    wrapper.unmount()
  })

  test('guest clicking Back leaves immediately without 3-option dialog', async () => {
    const { wrapper, router, sig } = await mountPlayerAt('/play/7?room=ROOM42', { isHost: false })

    await wrapper.get('.player-bar button[aria-label="返回"]').trigger('click')
    await flushPromises()

    expect(document.querySelector('[data-testid="global-dialog"]')).toBeNull()
    expect(state.api.roomClose).not.toHaveBeenCalled()
    expect(sig.closeCalls[0]).toEqual({ sendLeave: true })
    expect(router.currentRoute.value.path).toBe('/rooms')

    wrapper.unmount()
  })

  test('solo mode Back exits directly and Esc uses 2-button confirm without consecutive dialogs', async () => {
    const { router } = await mountPlayerAt('/play/7')

    // First Esc dismisses auto-opened KeymapHintOverlay
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    await nextTick()
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    await flushPromises()
    expect(document.querySelector('[data-testid="global-dialog"]')).not.toBeNull()
    expect(document.querySelector('[data-testid="global-dialog-secondary"]')).toBeNull()
    expect(document.querySelector('[data-testid="global-dialog-confirm"]').textContent.trim()).toBe('退出游戏')

    document.querySelector('[data-testid="global-dialog-confirm"]').click()
    await flushPromises()
    expect(document.querySelector('[data-testid="global-dialog"]')).toBeNull()
    expect(router.currentRoute.value.path).toBe('/')
  })

  test('browser back / route leave prompts host, cancel stays without loop, leave completes cleanly', async () => {
    const { wrapper, router } = await mountPlayerAt('/play/7?room=ROOM42', { isHost: true })

    // Trigger route leave (same guard path as browser back / mobile system back)
    const navCancel = router.back()
    await flushPromises()

    expect(document.querySelector('[data-testid="global-dialog"]')).not.toBeNull()
    document.querySelector('[data-testid="global-dialog-cancel"]').click()
    await navCancel
    await flushPromises()

    expect(router.currentRoute.value.fullPath).toBe('/play/7?room=ROOM42')
    expect(document.querySelector('[data-testid="global-dialog"]')).toBeNull()
    expect(state.flushSpy).not.toHaveBeenCalled()

    // Now navigate back again and choose 暂时离开
    const navLeave = router.back()
    await flushPromises()
    expect(document.querySelector('[data-testid="global-dialog"]')).not.toBeNull()
    document.querySelector('[data-testid="global-dialog-confirm"]').click()
    await navLeave
    await flushPromises()

    expect(state.flushSpy).toHaveBeenCalledTimes(1)
    expect(router.currentRoute.value.path).toBe('/rooms')

    wrapper.unmount()
  })

  test('solo-to-room promotion router.replace does not trigger host leave dialog', async () => {
    const { wrapper, router } = await mountPlayerAt('/play/7')

    await wrapper.get('[data-testid="solo-to-room-btn"]').trigger('click')
    await flushPromises()

    expect(state.api.roomCreate).toHaveBeenCalledTimes(1)
    expect(router.currentRoute.value.fullPath).toBe('/play/7?room=NEW999')
    expect(document.querySelector('[data-testid="global-dialog"]')).toBeNull()
  })

  test('solo mode Back button exits directly without dialog', async () => {
    const { wrapper, router } = await mountPlayerAt('/play/7')

    await wrapper.get('.player-bar button[aria-label="返回"]').trigger('click')
    await flushPromises()

    expect(document.querySelector('[data-testid="global-dialog"]')).toBeNull()
    expect(state.flushSpy).toHaveBeenCalledTimes(1)
    expect(router.currentRoute.value.path).toBe('/')
  })

  test('browser back choosing 关闭房间 stays on room route when roomClose fails', async () => {
    state.api.roomClose.mockRejectedValueOnce(new Error('网络错误'))
    const { router } = await mountPlayerAt('/play/7?room=ROOM42', { isHost: true })

    const nav = router.back()
    await flushPromises()
    document.querySelector('[data-testid="global-dialog-secondary"]').click()
    await nav
    await flushPromises()

    expect(state.api.roomClose).toHaveBeenCalledWith('ROOM42')
    expect(router.currentRoute.value.fullPath).toBe('/play/7?room=ROOM42')
    expect(document.querySelector('[data-testid="toast-error"]')?.textContent).toContain('网络错误')
  })

  test('fatal room error screen Back button leaves directly without leave modal', async () => {
    state.api.roomJoin.mockRejectedValueOnce(Object.assign(new Error('房间不存在'), { status: 404, code: 'room_not_found' }))
    const { wrapper, router } = await mountPlayerAt('/play/7?room=NOPE99', { isHost: true })

    await wrapper.get('.error-actions button').trigger('click')
    await flushPromises()

    expect(document.querySelector('[data-testid="global-dialog"]')).toBeNull()
    expect(router.currentRoute.value.path).toBe('/rooms')
  })
})
