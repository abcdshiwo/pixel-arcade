import { flushPromises, mount, RouterLinkStub } from '@vue/test-utils'
import { nextTick, reactive, ref } from 'vue'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'

const harness = vi.hoisted(() => {
  const storedValues = new Map()
  const storage = {
    get length() { return storedValues.size },
    clear: () => storedValues.clear(),
    getItem: (key) => storedValues.get(String(key)) ?? null,
    key: (index) => [...storedValues.keys()][index] ?? null,
    removeItem: (key) => storedValues.delete(String(key)),
    setItem: (key, value) => storedValues.set(String(key), String(value)),
  }
  Object.defineProperty(globalThis, 'localStorage', {
    configurable: true,
    value: storage,
  })
  Object.defineProperty(globalThis, 'sessionStorage', {
    configurable: true,
    value: storage,
  })

  return {
    api: {
      romDetail: vi.fn(),
      romsPublic: vi.fn(),
      romsMine: vi.fn(),
      romsFavorites: vi.fn(),
      romVersions: vi.fn(),
      romFavorite: vi.fn(),
      romUnfavorite: vi.fn(),
      roomsPublic: vi.fn(),
      roomsMine: vi.fn(),
      roomQuickMatch: vi.fn(),
      roomCreate: vi.fn(),
      roomJoin: vi.fn(),
      romBuild: vi.fn(),
      saveUpload: vi.fn(),
      saveLoad: vi.fn(),
      settings: vi.fn(),
    },
    auth: null,
    settings: null,
    route: null,
    routerPush: vi.fn(),
    routerReplace: vi.fn(() => Promise.resolve()),
    input: null,
    resolveBuildArtifacts: vi.fn(),
    signal: null,
    rtc: null,
    storage,
  }
})

vi.mock('vue-router', () => ({
  useRoute: () => harness.route,
  useRouter: () => ({
    push: harness.routerPush,
    replace: harness.routerReplace,
  }),
}))

vi.mock('../../src/api/client.js', () => ({ api: harness.api }))

vi.mock('../../src/composables/useAuth.js', () => ({
  useAuth: () => harness.auth,
}))

vi.mock('../../src/composables/useSettings.js', () => ({
  useSettings: () => ({ settings: harness.settings }),
}))

vi.mock('../../src/composables/useInputMapping.js', async (importOriginal) => ({
  ...(await importOriginal()),
  useInputMapping: () => harness.input,
}))

vi.mock('../../src/composables/nostalgist.js', async (importOriginal) => ({
  ...(await importOriginal()),
  resolveBuildArtifacts: (...args) => harness.resolveBuildArtifacts(...args),
}))

vi.mock('../../src/composables/useGamepads.js', () => ({
  useGamepads: vi.fn(),
}))

vi.mock('../../src/composables/useRoomSignal.js', () => ({
  useRoomSignal: () => harness.signal,
}))

vi.mock('../../src/composables/useWebRTC.js', () => ({
  useWebRTC: () => harness.rtc,
}))

vi.mock('../../src/composables/useEmulator.js', async () => {
  const { ref: vueRef } = await import('vue')
  return {
    useEmulator: () => {
      const wrapperRef = vueRef(null)
      return {
        wrapperRef,
        boot: vi.fn(async () => {
          const canvas = document.createElement('canvas')
          canvas.className = 'portal-canvas'
          canvas.captureStream = vi.fn(() => ({ addTrack: vi.fn(), getTracks: () => [] }))
          wrapperRef.value?.append(canvas)
        }),
        destroy: vi.fn(async () => {}),
        saveState: vi.fn(async () => new Blob(['state'])),
        loadState: vi.fn(async () => {}),
        captureCoverBlob: vi.fn(async () => new Blob(['png'], { type: 'image/png' })),
        captureAudioStream: vi.fn(() => null),
        captureStream: vi.fn(),
        toggleFullscreen: vi.fn(),
        canvas: () => wrapperRef.value?.querySelector('.portal-canvas') || null,
      }
    },
  }
})

import LobbyHeroBanner from '../../src/components/LobbyHeroBanner.vue'
import Gallery from '../../src/views/Gallery.vue'
import Rooms from '../../src/views/Rooms.vue'
import RoomPanel from '../../src/components/emulator-portal/RoomPanel.vue'
import Player from '../../src/views/Player.vue'

const wrappers = []

function track(wrapper) {
  wrappers.push(wrapper)
  return wrapper
}

function createSignal() {
  const handlers = new Map()
  const connected = ref(false)
  return {
    connected,
    on: vi.fn((event, handler) => handlers.set(event, handler)),
    connect: vi.fn(() => {
      connected.value = true
      queueMicrotask(() => {
        handlers.get('welcome')?.({
          peerId: 'host-1',
          isHost: true,
          peers: [{ id: 'host-1', username: 'arcader', isHost: true }],
          chat: [],
        })
      })
    }),
    sendChat: vi.fn(),
    close: vi.fn(),
  }
}

beforeEach(() => {
  vi.clearAllMocks()
  harness.storage.clear()
  harness.route = reactive({
    name: 'Gallery',
    path: '/',
    fullPath: '/',
    meta: {},
    query: {},
  })
  harness.auth = {
    user: ref({ id: 7, username: 'arcader', role: 'user' }),
    isAuthed: ref(true),
    loading: ref(false),
  }
  harness.settings = ref({
    siteTitle: '像素游戏厅',
    netplayEnabled: true,
    guestPlayEnabled: true,
    registrationEnabled: true,
  })
  harness.input = {
    retroarchConfig: ref({}),
    mapping: ref({ keyboard: {}, gamepad: {} }),
  }
  harness.signal = createSignal()
  harness.rtc = {
    setIceServers: vi.fn(),
    sendData: vi.fn(),
    sendControlPulse: vi.fn(async () => true),
    startCall: vi.fn(),
    closePeer: vi.fn(),
    close: vi.fn(),
    handleOffer: vi.fn(async () => {}),
    handleAnswer: vi.fn(async () => {}),
    handleIce: vi.fn(async () => {}),
  }
  harness.api.romsPublic.mockResolvedValue({ roms: [], total: 0, page: 1, limit: 24, hasMore: false })
  harness.api.romsMine.mockResolvedValue({ roms: [] })
  harness.api.romsFavorites.mockResolvedValue({ roms: [], total: 0, page: 1, limit: 1, hasMore: false })
  harness.api.roomsPublic.mockResolvedValue({ rooms: [] })
  harness.api.roomsMine.mockResolvedValue({ rooms: [] })
})

afterEach(() => {
  while (wrappers.length) wrappers.pop().unmount()
})

describe('LobbyHeroBanner, Rooms Quick-Match & Vacant-2P Badges, and Solo-to-Room Co-op', () => {
  test('LobbyHeroBanner renders vacant 2P pills, navigates via room code input, and handles quick-match codes + handoff', async () => {
    harness.api.roomsPublic.mockResolvedValue({
      rooms: [
        {
          id: 1,
          code: 'AB23CD',
          name: '周末双打',
          romTitle: "The King of Fighters '97 (NGM-2320)",
          localizedTitle: { zh: '拳皇 97', en: "The King of Fighters '97 (NGM-2320)" },
          romSetName: 'kof97',
          romPlatform: 'arcade',
          coreName: 'fbneo',
          hasPassword: false,
          hasVacantP2: true,
          hostOnline: true,
        },
        {
          id: 4,
          code: 'OFF123',
          name: '房主离线房',
          romTitle: '魂斗罗',
          hasPassword: false,
          hasVacantP2: true,
          hostOnline: false,
        },
        {
          id: 2,
          code: 'PW9999',
          name: '私密房',
          romTitle: '合金弹头 X',
          hasPassword: true,
          hasVacantP2: true,
        },
        {
          id: 3,
          code: 'FULL01',
          name: '满员房',
          romTitle: '三国战纪',
          hasPassword: false,
          hasVacantP2: false,
        },
      ],
    })

    const wrapper = track(
      mount(LobbyHeroBanner, {
        global: { stubs: { RouterLink: RouterLinkStub } },
      }),
    )
    await flushPromises()

    expect(wrapper.text()).toContain('联机大厅')
    expect(wrapper.text()).toContain('当前 1 个房间缺 2P，点一下就能进房一起玩！')

    const pills = wrapper.findAll('[data-testid="lobby-vacant-pill"]')
    expect(pills).toHaveLength(1)
    expect(pills[0].text()).toContain('拳皇 97')
    expect(pills[0].text()).toContain('缺 2P')

    await pills[0].trigger('click')
    expect(harness.routerPush).toHaveBeenLastCalledWith('/join/AB23CD')

    // Inline 6-char room code form normalizes input and navigates to /join/:code
    const codeInput = wrapper.get('[data-testid="lobby-code-input"]')
    await codeInput.setValue('ab23cd')
    await wrapper.get('form.lobby-code-form').trigger('submit')
    expect(harness.routerPush).toHaveBeenLastCalledWith('/join/AB23CD')

    // Quick-match button calls roomQuickMatch, stores ticket & reserveToken in sessionStorage, navigates to /join/:code
    harness.api.roomQuickMatch.mockResolvedValueOnce({
      room: { code: 'QM7788' },
      ticket: 'hmac-ticket-123',
      reserveToken: 'resv-456',
    })
    await wrapper.get('[data-testid="lobby-quick-match-btn"]').trigger('click')
    await flushPromises()
    expect(harness.api.roomQuickMatch).toHaveBeenCalledTimes(1)
    expect(harness.storage.getItem('room:QM7788:ticket')).toBe('hmac-ticket-123')
    expect(harness.storage.getItem('room:QM7788:reserve')).toBe('resv-456')
    expect(harness.routerPush).toHaveBeenLastCalledWith('/join/QM7788')

    // Quick-match no_vacant_room displays friendly hint
    const noRoom = Object.assign(new Error('暂无空位公开房间'), { status: 404, code: 'no_vacant_room' })
    harness.api.roomQuickMatch.mockRejectedValueOnce(noRoom)
    await wrapper.get('[data-testid="lobby-quick-match-btn"]').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('暂无空位公开房，去选款游戏开一间吧')

    // Rate limited error shows distinct message instead of "no vacant room"
    const rateErr = Object.assign(new Error('请求过于频繁'), { status: 429, code: 'rate_limited' })
    harness.api.roomQuickMatch.mockRejectedValueOnce(rateErr)
    await wrapper.get('[data-testid="lobby-quick-match-btn"]').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('操作太频繁')
  })

  test('LobbyHeroBanner excludes offline rooms from vacant count and guides guests to login when guest play is disabled', async () => {
    harness.api.roomsPublic.mockResolvedValueOnce({
      rooms: [
        {
          id: 1,
          code: 'OFF001',
          name: '离线等待房',
          romTitle: '拳皇 97',
          hasPassword: false,
          hasVacantP2: true,
          allowPlay: true,
          hostOnline: false,
        },
      ],
    })
    const offlineOnly = track(
      mount(LobbyHeroBanner, { global: { stubs: { RouterLink: RouterLinkStub } } }),
    )
    await flushPromises()
    expect(offlineOnly.findAll('[data-testid="lobby-vacant-pill"]')).toHaveLength(0)
    expect(offlineOnly.text()).not.toContain('缺 2P')
    expect(offlineOnly.text()).toContain('等待房主回来')

    harness.api.roomsPublic.mockRejectedValueOnce(
      Object.assign(new Error('请先登录'), { code: 'guest_play_disabled', status: 401 }),
    )
    const guestBlocked = track(
      mount(LobbyHeroBanner, { global: { stubs: { RouterLink: RouterLinkStub } } }),
    )
    await flushPromises()
    expect(guestBlocked.find('[data-testid="lobby-quick-match-btn"]').exists()).toBe(false)
    expect(guestBlocked.get('[data-testid="lobby-quick-login-btn"]').text()).toContain('登录后加入')
  })

  test('LobbyHeroBanner shows retryable error on load failure and pauses polling when tab is hidden', async () => {
    vi.useFakeTimers()
    const origVis = Object.getOwnPropertyDescriptor(document, 'visibilityState')
    let currentVis = 'visible'
    Object.defineProperty(document, 'visibilityState', {
      configurable: true,
      get: () => currentVis,
    })

    try {
      harness.api.roomsPublic.mockRejectedValueOnce(
        Object.assign(new Error('网络连接失败'), { code: 'network_error', status: 0 }),
      )
      const wrapper = track(mount(LobbyHeroBanner, { global: { stubs: { RouterLink: RouterLinkStub } } }))
      await flushPromises()

      expect(wrapper.find('[data-testid="lobby-load-error"]').exists()).toBe(true)

      harness.api.roomsPublic.mockResolvedValue({ rooms: [] })
      await wrapper.get('[data-testid="lobby-retry-btn"]').trigger('click')
      await flushPromises()
      expect(wrapper.find('[data-testid="lobby-load-error"]').exists()).toBe(false)

      // Hide tab -> no polling calls over 65s
      const callsBeforeHidden = harness.api.roomsPublic.mock.calls.length
      currentVis = 'hidden'
      document.dispatchEvent(new Event('visibilitychange'))
      vi.advanceTimersByTime(65_000)
      await flushPromises()
      expect(harness.api.roomsPublic.mock.calls.length).toBe(callsBeforeHidden)

      // Show tab again -> triggers immediate refresh
      currentVis = 'visible'
      document.dispatchEvent(new Event('visibilitychange'))
      await flushPromises()
      expect(harness.api.roomsPublic.mock.calls.length).toBe(callsBeforeHidden + 1)
    } finally {
      if (origVis) Object.defineProperty(document, 'visibilityState', origVis)
      vi.useRealTimers()
    }
  })

  test('Gallery renders LobbyHeroBanner and supports 1-click card quick co-op room creation', async () => {
    harness.api.romsPublic.mockResolvedValue({
      roms: [
        {
          id: 12,
          title: '雪人兄弟',
          platform: 'arcade',
          setName: 'snowbros',
          setNameNormalized: 'snowbros',
          coreName: 'fbneo',
          isPublic: true,
        },
      ],
      total: 1,
      page: 1,
      limit: 24,
      hasMore: false,
      facets: { platforms: [{ id: 'arcade', count: 1 }], cores: [{ name: 'fbneo', count: 1 }] },
    })
    harness.api.roomCreate.mockResolvedValue({
      id: 99,
      code: 'SNOW2P',
      name: 'arcader 的 雪人兄弟',
      romId: 12,
      isPublic: true,
      allowPlay: true,
    })

    const wrapper = track(
      mount(Gallery, {
        global: { stubs: { RouterLink: RouterLinkStub } },
      }),
    )
    await flushPromises()

    expect(wrapper.find('[data-testid="lobby-hero-banner"]').exists()).toBe(true)

    const coopBtn = wrapper.get('[data-testid="card-quick-coop-btn"]')
    await coopBtn.trigger('click')
    await flushPromises()

    expect(harness.api.roomCreate).toHaveBeenCalledWith(
      expect.objectContaining({
        romId: 12,
        isPublic: true,
        allowPlay: true,
      }),
    )
    expect(harness.routerPush).toHaveBeenLastCalledWith('/play/12?room=SNOW2P')

    // Hides LobbyHeroBanner & quick co-op button when netplayEnabled is false
    harness.settings.value = { ...harness.settings.value, netplayEnabled: false }
    await nextTick()
    expect(wrapper.find('[data-testid="lobby-hero-banner"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="card-quick-coop-btn"]').exists()).toBe(false)
  })

  test('Rooms renders 缺 2P · 来一起玩 / 2P 已满 / 仅观战 badges, quick-match button, and ShareCardDialog button', async () => {
    harness.api.roomsMine.mockResolvedValue({
      rooms: [
        {
          id: 10,
          code: 'MINE01',
          name: '我的双打房',
          isPublic: true,
          allowPlay: true,
          hasVacantP2: true,
          hasPassword: false,
          romId: 5,
          romTitle: '魂斗罗',
          romPlatform: 'nes',
          coreName: 'fceumm',
          hostUsername: 'arcader',
        },
      ],
    })
    harness.api.roomsPublic.mockResolvedValue({
      rooms: [
        {
          id: 11,
          code: 'OPEN2P',
          name: '缺人速来',
          isPublic: true,
          hostOnline: true,
          allowPlay: true,
          hasVacantP2: true,
          hasPassword: false,
          romId: 6,
          romTitle: '合金弹头',
          romPlatform: 'arcade',
          coreName: 'fbneo',
          hostUsername: 'alice',
        },
        {
          id: 12,
          code: 'FULL2P',
          name: '双人激战中',
          isPublic: true,
          hostOnline: true,
          allowPlay: true,
          hasVacantP2: false,
          hasPassword: false,
          romId: 7,
          romTitle: '街头霸王 II',
          romPlatform: 'arcade',
          coreName: 'fbneo',
          hostUsername: 'bob',
        },
        {
          id: 13,
          code: 'WATCH1',
          name: '通关直播',
          isPublic: true,
          hostOnline: true,
          allowPlay: false,
          hasVacantP2: false,
          hasPassword: false,
          romId: 8,
          romTitle: '恶魔城',
          romPlatform: 'nes',
          coreName: 'fceumm',
          hostUsername: 'carol',
        },
      ],
    })
    harness.api.roomQuickMatch.mockResolvedValue({ room: { code: 'OPEN2P' } })

    const wrapper = track(
      mount(Rooms, {
        global: {
          stubs: {
            'router-link': RouterLinkStub,
            CreateRoomDialog: true,
            JoinRoomDialog: true,
            EditRoomDialog: true,
            teleport: true,
          },
        },
      }),
    )
    await flushPromises()

    const vacantBadges = wrapper.findAll('[data-testid="vacant-p2-badge"]')
    expect(vacantBadges).toHaveLength(2)
    expect(vacantBadges[0].text()).toBe('缺 2P · 来一起玩')
    expect(wrapper.text()).toContain('2P 已满 · 可观战')
    expect(wrapper.text()).toContain('仅观战')

    // Quick-match button in Rooms page head
    await wrapper.get('[data-testid="rooms-quick-match-btn"]').trigger('click')
    await flushPromises()
    expect(harness.api.roomQuickMatch).toHaveBeenCalledTimes(1)
    expect(harness.routerPush).toHaveBeenLastCalledWith('/join/OPEN2P')

    // Clicking 分享 on a room row opens ShareCardDialog without navigating away
    harness.routerPush.mockClear()
    const shareBtns = wrapper.findAll('[data-testid="room-row-share-btn"]')
    expect(shareBtns.length).toBeGreaterThanOrEqual(2)
    await shareBtns[1].trigger('click')
    await nextTick()

    expect(harness.routerPush).not.toHaveBeenCalled()
    const shareDialog = wrapper.get('[data-testid="share-card-dialog"]')
    expect(shareDialog.text()).toContain('OPEN2P')
  })

  test('RoomPanel copies clean /join/:code short invite URL and emits @share-card', async () => {
    const writeText = vi.fn(async () => {})
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText },
    })

    const wrapper = track(
      mount(RoomPanel, {
        props: {
          open: true,
          code: 'AB23CD',
          connected: true,
          isHost: true,
          allowPlay: true,
          mePeerId: 'p1',
          peers: { p1: { id: 'p1', username: 'arcader', isHost: true } },
          chat: [],
        },
      }),
    )

    await wrapper.get('[data-testid="copy-room-invite"]').trigger('click')
    await flushPromises()
    expect(writeText).toHaveBeenCalledWith(`${window.location.origin}/join/AB23CD`)

    await wrapper.get('[data-testid="open-room-share-card"]').trigger('click')
    expect(wrapper.emitted('share-card')).toHaveLength(1)
  })

  test('Player solo-to-room button creates public co-op room, replaces route with ?room=CODE, and opens ShareCardDialog', async () => {
    harness.route = reactive({
      name: 'Player',
      path: '/play/7',
      fullPath: '/play/7',
      meta: { fullscreen: true },
      query: {},
    })
    const soloRom = {
      id: 7,
      title: '魂斗罗',
      platform: 'nes',
      parentRomId: null,
      versionLabel: null,
      thumbnailUrl: '/api/roms/7/thumbnail',
      activeBuild: {
        id: 41,
        contentManifestSha256: 'manifest-sha',
        archives: [{ fileName: 'contra.nes', url: '/rom/contra.nes' }],
        core: {
          name: 'fceumm',
          version: '1.0.0',
          artifactFingerprint: 'fceumm-fp',
          jsUrl: '/cores/fceumm.js',
          wasmUrl: '/cores/fceumm.wasm',
          bios: [],
        },
      },
    }
    harness.api.romDetail.mockResolvedValue(soloRom)
    harness.api.romsMine.mockResolvedValue({ roms: [soloRom] })
    harness.api.romsPublic.mockResolvedValue({ roms: [] })
    harness.api.romVersions.mockResolvedValue({ versions: [soloRom] })
    harness.resolveBuildArtifacts.mockResolvedValue({
      rom: [{ fileName: 'contra.nes', fileContent: new Uint8Array([1, 2, 3]) }],
      bios: [],
    })
    harness.api.roomCreate.mockResolvedValue({
      id: 501,
      code: 'COOP77',
      name: 'arcader 的 魂斗罗',
      romId: 7,
      isPublic: true,
      allowPlay: true,
      hasPassword: false,
    })

    const wrapper = track(
      mount(Player, {
        props: { id: '7' },
        global: {
          stubs: {
            VirtualGamepad: true,
            InputSettings: true,
            teleport: true,
          },
        },
      }),
    )

    for (let i = 0; i < 4; i += 1) {
      await flushPromises()
      await nextTick()
    }

    const soloBtn = wrapper.get('[data-testid="solo-to-room-btn"]')
    expect(soloBtn.attributes('title')).toBe('一键开房邀好友一起玩')

    await soloBtn.trigger('click')
    for (let i = 0; i < 4; i += 1) {
      await flushPromises()
      await nextTick()
    }

    expect(harness.api.roomCreate).toHaveBeenCalledWith({
      name: 'arcader 的 魂斗罗',
      romId: 7,
      isPublic: true,
      allowPlay: true,
    })
    expect(harness.routerReplace).toHaveBeenCalledWith({
      path: '/play/7',
      query: { room: 'COOP77' },
    })
    expect(wrapper.find('[data-testid="solo-to-room-btn"]').exists()).toBe(false)
    expect(wrapper.find('.room-chip').exists()).toBe(true)

    const shareDialog = wrapper.get('[data-testid="share-card-dialog"]')
    expect(shareDialog.text()).toContain('COOP77')
    expect(shareDialog.text()).toContain('魂斗罗')
  })
})
