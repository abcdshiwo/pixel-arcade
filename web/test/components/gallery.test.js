import { flushPromises, mount, RouterLinkStub } from '@vue/test-utils'
import { nextTick, reactive, ref } from 'vue'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'

const harness = vi.hoisted(() => ({
  api: {
    romsPublic: vi.fn(),
    romsFavorites: vi.fn(),
    romFavorite: vi.fn(),
    romUnfavorite: vi.fn(),
    roomsPublic: vi.fn(),
    roomCreate: vi.fn(),
  },
  auth: null,
  route: null,
  routerPush: vi.fn(),
  routerReplace: vi.fn(() => Promise.resolve()),
  settings: null,
  dialogConfirm: vi.fn(() => Promise.resolve(true)),
  toastError: vi.fn(),
  toastSuccess: vi.fn(),
  toastInfo: vi.fn(),
}))

vi.mock('vue-router', () => ({
  useRoute: () => harness.route,
  useRouter: () => ({
    push: harness.routerPush,
    replace: harness.routerReplace,
  }),
}))

vi.mock('../../src/api/client.js', async (importOriginal) => {
  const actual = await importOriginal()
  return { ...actual, api: harness.api }
})

vi.mock('../../src/composables/useAuth.js', () => ({
  useAuth: () => harness.auth,
}))

vi.mock('../../src/composables/useSettings.js', () => ({
  useSettings: () => ({ settings: harness.settings }),
}))

vi.mock('../../src/composables/useDialog.js', () => ({
  useDialog: () => ({
    confirm: harness.dialogConfirm,
    alert: vi.fn(() => Promise.resolve()),
    prompt: vi.fn(() => Promise.resolve(null)),
  }),
  useToast: () => ({
    error: harness.toastError,
    success: harness.toastSuccess,
    info: harness.toastInfo,
  }),
}))

vi.mock('../../src/components/AppHeader.vue', () => ({
  default: { template: '<header class="app-header-stub" />' },
}))

import Gallery from '../../src/views/Gallery.vue'
import App from '../../src/App.vue'
import { useRecentPlays } from '../../src/composables/useRecentPlays.js'

const wrappers = []
const HASH = 'a'.repeat(64)

function makeRom(overrides = {}) {
  const id = overrides.id ?? 1
  const setName = overrides.setName ?? `set_${id}`
  return {
    id,
    title: `游戏 ${id}`,
    localizedTitle: null,
    platform: 'arcade',
    hardwareFamily: null,
    setName,
    setNameNormalized: setName,
    variantKind: 'official',
    datParentSetName: null,
    parentRomId: null,
    versionLabel: 'Original',
    coreName: 'fbneo',
    archiveLayout: 'standalone',
    thumbnailUrl: `/api/roms/${id}/thumbnail?v=${HASH}`,
    isPublic: true,
    isFavorite: false,
    versionCount: 0,
    createdAt: '2026-01-01T00:00:00Z',
    ...overrides,
  }
}

function galleryRows() {
  return [
    makeRom({
      id: 1,
      title: "The King of Fighters '97 (NGM-2320)",
      localizedTitle: { zh: '拳皇 97', en: "The King of Fighters '97 (NGM-2320)" },
      setName: 'kof97',
      hardwareFamily: 'Neo Geo MVS',
      versionLabel: 'Original',
      thumbnailMatchKind: 'exact',
    }),
    makeRom({
      id: 2,
      title: '合金弹头 Plus',
      setName: 'mslugps',
      hardwareFamily: 'Neo Geo MVS',
      variantKind: 'hack',
      versionLabel: 'Plus Edition',
      coreName: 'mame2003_plus',
      coreVersion: '62c7089',
      thumbnailMatchKind: 'alias',
      versionCount: 3,
    }),
    makeRom({
      id: 3,
      title: '街头霸王 II Bootleg',
      setName: 'sf2boot',
      variantKind: 'bootleg',
      versionLabel: 'Bootleg B',
      parentRomId: 1,
      datParentSetName: 'sf2',
      archiveLayout: 'split',
      thumbnailMatchKind: 'parent',
    }),
    makeRom({
      id: 4,
      title: '三国战纪 参考版',
      setName: 'kovref',
      variantKind: 'official',
      versionLabel: 'World',
      thumbnailMatchKind: 'source_reference',
    }),
    makeRom({
      id: 5,
      title: '无截图游戏',
      setName: 'noimage',
      variantKind: null,
      versionLabel: null,
      thumbnailUrl: null,
    }),
  ]
}

function defaultFacets(rows) {
  const platCounts = new Map()
  const coreCounts = new Map()
  for (const r of rows) {
    if (r.platform) platCounts.set(r.platform, (platCounts.get(r.platform) || 0) + 1)
    if (r.coreName) coreCounts.set(r.coreName, (coreCounts.get(r.coreName) || 0) + 1)
  }
  return {
    platforms: [...platCounts.entries()].map(([id, count]) => ({ id, count })),
    cores: [...coreCounts.entries()].map(([name, count]) => ({ name, count })),
  }
}

async function mountGallery(rows = galleryRows(), {
  authed = true,
  user = authed ? { id: 1, username: 'alice', role: 'user' } : null,
  guestPlayEnabled = true,
  siteSubtitle = '打开浏览器就能和朋友一起玩经典游戏',
  facets = defaultFacets(rows),
  hasMore = false,
  total = rows.length,
} = {}) {
  harness.auth = { isAuthed: ref(authed), user: ref(user) }
  harness.settings = ref({ guestPlayEnabled, netplayEnabled: true, registrationEnabled: true, siteSubtitle })
  harness.api.romsPublic.mockResolvedValue({
    roms: rows,
    total,
    page: 1,
    limit: 24,
    hasMore,
    facets,
  })
  harness.api.romsFavorites.mockResolvedValue({
    roms: rows.filter((r) => r.isFavorite),
    total: rows.filter((r) => r.isFavorite).length,
    page: 1,
    limit: 24,
    hasMore: false,
  })
  harness.api.roomsPublic.mockResolvedValue({ rooms: [] })

  const wrapper = mount(Gallery, {
    global: {
      stubs: { RouterLink: RouterLinkStub },
    },
  })
  wrappers.push(wrapper)
  await flushPromises()
  return wrapper
}

function card(wrapper, id) {
  return wrapper.get(`[data-rom-id="${id}"]`)
}

beforeEach(() => {
  vi.clearAllMocks()
  harness.route = reactive({ name: 'Gallery', meta: {}, query: {} })
  harness.api.romFavorite.mockResolvedValue({ ok: true })
  harness.api.romUnfavorite.mockResolvedValue({ ok: true })
  harness.dialogConfirm.mockResolvedValue(true)
})

afterEach(() => {
  while (wrappers.length) wrappers.pop().unmount()
})

describe('Gallery', () => {
  test('uses one unified shell theme across Gallery and other routes (no gallery-only class)', async () => {
    harness.auth = { isAuthed: ref(false), user: ref(null) }
    harness.settings = ref({ guestPlayEnabled: true, netplayEnabled: true })
    const wrapper = mount(App, {
      global: {
        stubs: {
          AppHeader: true,
          RouterView: true,
          DialogHost: true,
          ToastHost: true,
        },
      },
    })
    wrappers.push(wrapper)

    expect(wrapper.get('.app-shell').classes()).not.toContain('app-shell--gallery')
    harness.route.name = 'Rooms'
    await nextTick()
    expect(wrapper.get('.app-shell').classes()).not.toContain('app-shell--gallery')
  })

  test('shows newbie explanation for empty or default siteSubtitle and preserves custom subtitle', async () => {
    const defaultWrapper = await mountGallery([], {
      siteSubtitle: 'Pixel Arcade 在线怀旧游戏厅',
    })
    expect(defaultWrapper.get('[data-testid="gallery-subtitle"]').text()).toBe(
      '免安装在浏览器里玩老游戏，发个链接就能和朋友一起玩',
    )

    const emptyWrapper = await mountGallery([], { siteSubtitle: '   ' })
    expect(emptyWrapper.get('[data-testid="gallery-subtitle"]').text()).toBe(
      '免安装在浏览器里玩老游戏，发个链接就能和朋友一起玩',
    )
  })

  test('renders site intro, localized titles, friendly badges, and hides empty placeholders', async () => {
    const wrapper = await mountGallery()

    expect(wrapper.get('[data-testid="gallery-subtitle"]').text()).toBe('打开浏览器就能和朋友一起玩经典游戏')
    expect(wrapper.findAll('.game-card')).toHaveLength(5)

    const kof = card(wrapper, 1)
    expect(kof.get('.game-title').text()).toBe('拳皇 97')
    expect(kof.get('.game-title-en').text()).toBe("The King of Fighters '97 (NGM-2320)")
    expect(kof.attributes('aria-label')).toContain('拳皇 97')
    expect(kof.get('img').attributes('width')).toBe('320')
    expect(kof.get('img').attributes('height')).toBe('240')

    const hack = card(wrapper, 2)
    expect(hack.get('.variant-badge').text()).toBe('改版')

    const cloneBadges = card(wrapper, 3).findAll('.variant-badge').map((b) => b.text())
    expect(cloneBadges).toEqual(['复刻', '分支版'])

    const noMeta = card(wrapper, 5)
    expect(noMeta.find('.variant-badge').exists()).toBe(false)
    expect(noMeta.get('.thumbnail-fallback').text()).toContain('暂无封面')
  })

  test('hides unknown thumbnail evidence badge when thumbnailMatchKind is omitted', async () => {
    const wrapper = await mountGallery([
      makeRom({ id: 10, title: '标准卡片' }),
    ])
    const item = card(wrapper, 10)
    expect(item.find('img').exists()).toBe(true)
    expect(item.find('.thumbnail-evidence').exists()).toBe(false)
  })

  test('separates 500 error hint from offline hint and avoids duplicate network wording', async () => {
    harness.auth = { isAuthed: ref(false), user: ref(null) }
    harness.settings = ref({ guestPlayEnabled: true, netplayEnabled: false })

    // 500 error must NOT ask the user to check their network
    harness.api.romsPublic.mockRejectedValueOnce(
      Object.assign(new Error('服务器内部错误'), { code: 'internal', status: 500 }),
    )
    const w500 = mount(Gallery, { global: { stubs: { RouterLink: RouterLinkStub } } })
    wrappers.push(w500)
    await flushPromises()
    const err500 = w500.get('[data-testid="gallery-error"]').text()
    expect(err500).toContain('服务器内部错误')
    expect(err500).not.toContain('检查网络')
    expect(err500).toContain('服务暂时出了点问题')

    // Offline error already mentioning 检查网络 must NOT repeat it
    harness.api.romsPublic.mockRejectedValueOnce(
      Object.assign(new Error('网络连接失败，请检查网络后重试'), { code: 'network_error', status: 0 }),
    )
    const wOffline = mount(Gallery, { global: { stubs: { RouterLink: RouterLinkStub } } })
    wrappers.push(wOffline)
    await flushPromises()
    const errOffline = wOffline.get('[data-testid="gallery-error"]').text()
    expect(errOffline).toContain('网络连接失败，请检查网络后重试')
    expect(errOffline.match(/检查网络/g)?.length ?? 0).toBe(1)
  })

  test('shows error state with retry button instead of empty state when loading fails', async () => {
    harness.auth = { isAuthed: ref(true), user: ref({ id: 1, username: 'alice' }) }
    harness.settings = ref({ guestPlayEnabled: true, netplayEnabled: true })
    harness.api.roomsPublic.mockResolvedValue({ rooms: [] })
    harness.api.romsFavorites.mockResolvedValue({ roms: [], total: 0, page: 1, limit: 1, hasMore: false })

    const netErr = Object.assign(new Error('网络连接失败'), { code: 'network_error', status: 0 })
    harness.api.romsPublic.mockRejectedValueOnce(netErr)

    const wrapper = mount(Gallery, { global: { stubs: { RouterLink: RouterLinkStub } } })
    wrappers.push(wrapper)
    await flushPromises()

    expect(wrapper.find('[data-testid="gallery-error"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="gallery-empty"]').exists()).toBe(false)
    expect(wrapper.get('[data-testid="gallery-error"]').text()).toContain('网络连接失败')

    harness.api.romsPublic.mockResolvedValueOnce({
      roms: [makeRom({ id: 1, title: '恢复的游戏' })],
      total: 1,
      page: 1,
      limit: 24,
      hasMore: false,
      facets: { platforms: [{ id: 'arcade', count: 1 }], cores: [{ name: 'fbneo', count: 1 }] },
    })
    await wrapper.get('[data-testid="gallery-retry-btn"]').trigger('click')
    await flushPromises()

    expect(wrapper.find('[data-testid="gallery-error"]').exists()).toBe(false)
    expect(wrapper.findAll('.game-card')).toHaveLength(1)
  })

  test('supports server pagination load-more and debounced server search', async () => {
    vi.useFakeTimers()
    try {
      const page1 = [makeRom({ id: 1, title: '第一页游戏' })]
      const page2 = [makeRom({ id: 2, title: '第二页游戏' })]
      const wrapper = await mountGallery(page1, { hasMore: true, total: 2 })

      const loadMoreBtn = wrapper.get('[data-testid="load-more-btn"]')
      expect(loadMoreBtn.text()).toContain('加载更多')

      harness.api.romsPublic.mockResolvedValueOnce({
        roms: page2,
        total: 2,
        page: 2,
        limit: 24,
        hasMore: false,
      })
      await loadMoreBtn.trigger('click')
      await flushPromises()
      expect(harness.api.romsPublic).toHaveBeenLastCalledWith(
        expect.objectContaining({ page: 2, limit: 24, sort: 'new' }),
        expect.any(Object),
      )
      expect(wrapper.findAll('.game-card')).toHaveLength(2)
      expect(wrapper.find('[data-testid="load-more-btn"]').exists()).toBe(false)

      // Search input is debounced
      const beforeSearchCalls = harness.api.romsPublic.mock.calls.length
      harness.api.romsPublic.mockResolvedValueOnce({
        roms: [makeRom({ id: 9, title: '魂斗罗' })],
        total: 1,
        page: 1,
        limit: 24,
        hasMore: false,
        facets: { platforms: [{ id: 'nes', count: 1 }], cores: [{ name: 'fceumm', count: 1 }] },
      })
      await wrapper.get('input[aria-label="搜索游戏"]').setValue('魂斗罗')
      expect(harness.api.romsPublic.mock.calls.length).toBe(beforeSearchCalls)

      vi.advanceTimersByTime(300)
      await flushPromises()
      expect(harness.api.romsPublic).toHaveBeenLastCalledWith(
        expect.objectContaining({ q: '魂斗罗', page: 1, limit: 24, facets: true }),
        expect.any(Object),
      )
      expect(wrapper.findAll('.game-card')).toHaveLength(1)
    } finally {
      vi.useRealTimers()
    }
  })

  test('ignores stale responses when newer search completes first', async () => {
    const resolvers = []
    harness.auth = { isAuthed: ref(false), user: ref(null) }
    harness.settings = ref({ guestPlayEnabled: true, netplayEnabled: false })
    harness.api.romsPublic.mockImplementation(() => new Promise((resolve) => {
      resolvers.push(resolve)
    }))

    const wrapper = mount(Gallery, { global: { stubs: { RouterLink: RouterLinkStub } } })
    wrappers.push(wrapper)

    // Change sort immediately -> spawns second request while first is still pending
    await wrapper.get('[data-testid="sort-filter"]').setValue('name')
    await nextTick()
    expect(resolvers.length).toBeGreaterThanOrEqual(2)

    // Resolve newest request first
    resolvers[1]({
      roms: [makeRom({ id: 20, title: '最新响应游戏' })],
      total: 1,
      page: 1,
      limit: 24,
      hasMore: false,
      facets: { platforms: [{ id: 'arcade', count: 1 }], cores: [{ name: 'fbneo', count: 1 }] },
    })
    await flushPromises()
    expect(wrapper.get('.game-card').attributes('data-rom-id')).toBe('20')

    // Now resolve stale request -> must NOT overwrite newest state
    resolvers[0]({
      roms: [makeRom({ id: 10, title: '过期响应游戏' })],
      total: 1,
      page: 1,
      limit: 24,
      hasMore: false,
      facets: { platforms: [{ id: 'arcade', count: 1 }], cores: [{ name: 'fbneo', count: 1 }] },
    })
    await flushPromises()
    expect(wrapper.get('.game-card').attributes('data-rom-id')).toBe('20')
  })

  test('explains why login is required before redirecting guests when guest play is disabled', async () => {
    const guest = await mountGallery(galleryRows(), { authed: false, guestPlayEnabled: false })

    // User cancels dialog -> stays on Gallery
    harness.dialogConfirm.mockResolvedValueOnce(false)
    await card(guest, 1).trigger('click')
    await flushPromises()
    expect(harness.dialogConfirm).toHaveBeenCalledWith(
      expect.objectContaining({
        title: '登录后即可游玩',
        message: expect.stringContaining('拳皇 97'),
      }),
    )
    expect(harness.routerPush).not.toHaveBeenCalled()

    // User confirms dialog -> redirects to login with redirect back to game
    harness.dialogConfirm.mockResolvedValueOnce(true)
    await card(guest, 1).trigger('click')
    await flushPromises()
    expect(harness.routerPush).toHaveBeenLastCalledWith(
      `/auth?redirect=${encodeURIComponent('/play/1')}`,
    )

    // Enabled guest enters directly without prompt
    harness.dialogConfirm.mockClear()
    const enabledGuest = await mountGallery(galleryRows(), { authed: false, guestPlayEnabled: true })
    await card(enabledGuest, 3).trigger('keydown', { key: 'Enter' })
    expect(harness.dialogConfirm).not.toHaveBeenCalled()
    expect(harness.routerPush).toHaveBeenLastCalledWith('/play/3')
  })

  test('uses ids parameter for recent plays tab and keeps core filter inside advanced filters', async () => {
    harness.auth = { isAuthed: ref(false), user: ref(null) }
    const { recordRecentPlay, clearRecentPlays } = useRecentPlays()
    clearRecentPlays()
    recordRecentPlay(301, 2000)
    recordRecentPlay(302, 5000)

    const rows = [
      makeRom({ id: 301, title: '魂斗罗', platform: 'nes', coreName: 'fceumm', setName: 'contra' }),
      makeRom({ id: 302, title: '缩小帽', platform: 'gba', coreName: 'mgba', setName: 'minish_cap' }),
    ]

    try {
      const wrapper = await mountGallery(rows, { authed: false, guestPlayEnabled: true })

      // Advanced filters collapsed by default
      expect(wrapper.find('[data-testid="core-filter"]').exists()).toBe(false)
      await wrapper.get('[data-testid="advanced-filters-toggle"]').trigger('click')
      expect(wrapper.find('[data-testid="core-filter"]').exists()).toBe(true)

      await wrapper.get('[data-testid="core-filter"]').setValue('mgba')
      await flushPromises()
      expect(harness.api.romsPublic).toHaveBeenLastCalledWith(
        expect.objectContaining({ core: 'mgba' }),
        expect.any(Object),
      )

      // Switch to recent tab -> fetches by ids
      await wrapper.get('[data-testid="core-filter"]').setValue('all')
      harness.api.romsPublic.mockResolvedValueOnce({
        roms: [rows[1], rows[0]],
        total: 2,
        page: 1,
        limit: 24,
        hasMore: false,
      })
      await wrapper.get('[data-testid="recent-tab"]').trigger('click')
      await flushPromises()
      expect(harness.api.romsPublic).toHaveBeenLastCalledWith(
        expect.objectContaining({ ids: [302, 301] }),
        expect.any(Object),
      )
      expect(wrapper.findAll('.game-card').map((c) => c.attributes('data-rom-id'))).toEqual(['302', '301'])
    } finally {
      clearRecentPlays()
    }
  })

  test('refreshes state and exits favorites tab immediately on logout', async () => {
    const wrapper = await mountGallery(
      [makeRom({ id: 1, title: '收藏游戏', isFavorite: true })],
      { authed: true, user: { id: 1, username: 'alice' } },
    )

    await wrapper.get('[data-testid="favorites-tab"]').trigger('click')
    await flushPromises()
    expect(wrapper.get('[data-testid="favorites-tab"]').classes()).toContain('active')

    // Simulate logout
    harness.auth.user.value = null
    harness.auth.isAuthed.value = false
    await flushPromises()
    await nextTick()

    expect(wrapper.find('[data-testid="favorites-tab"]').exists()).toBe(false)
    expect(wrapper.get('button.library-tab').classes()).toContain('active')
  })

  test('uses toast instead of window.alert on favorite failure and prevents concurrent toggles', async () => {
    let rejectFav
    harness.api.romFavorite.mockImplementationOnce(
      () => new Promise((_, reject) => { rejectFav = reject }),
    )
    const origAlert = window.alert
    const alertSpy = vi.fn()
    window.alert = alertSpy
    try {
      const wrapper = await mountGallery([makeRom({ id: 7, title: '星标游戏', isFavorite: false })])
      const favBtn = card(wrapper, 7).get('.favorite-button')

      await favBtn.trigger('click')
      await favBtn.trigger('click')
      expect(harness.api.romFavorite).toHaveBeenCalledTimes(1)

      rejectFav(Object.assign(new Error('操作失败'), { code: 'rate_limited', status: 429 }))
      await flushPromises()

      expect(alertSpy).not.toHaveBeenCalled()
      expect(harness.toastError).toHaveBeenCalledWith(expect.stringContaining('频繁'))
      expect(favBtn.attributes('aria-pressed')).toBe('false')
    } finally {
      window.alert = origAlert
    }
  })
})
