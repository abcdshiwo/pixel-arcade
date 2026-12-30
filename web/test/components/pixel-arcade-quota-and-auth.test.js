import { flushPromises, mount, RouterLinkStub } from '@vue/test-utils'
import { nextTick, reactive, ref } from 'vue'
import { beforeEach, describe, expect, test, vi } from 'vitest'

const harness = vi.hoisted(() => ({
  api: {
    romsMine: vi.fn(),
    romsPublic: vi.fn(),
    romsTrash: vi.fn(),
    romFavorite: vi.fn(),
    romUnfavorite: vi.fn(),
    adminStats: vi.fn(),
    adminSettings: vi.fn(),
    adminUpdateSettings: vi.fn(),
    adminUsers: vi.fn(),
    adminRoms: vi.fn(),
    adminUpdateUser: vi.fn(),
    adminDeleteUser: vi.fn(),
    adminResetUserPassword: vi.fn(),
    adminRooms: vi.fn(),
    adminCloseRoom: vi.fn(),
  },
  auth: null,
  settings: null,
  updateLocal: vi.fn(),
  route: null,
  routerPush: vi.fn(),
}))

vi.mock('vue-router', () => ({
  useRoute: () => harness.route,
  useRouter: () => ({ push: harness.routerPush }),
}))

vi.mock('../../src/api/client.js', () => ({ api: harness.api }))

vi.mock('../../src/composables/useAuth.js', () => ({
  useAuth: () => harness.auth,
}))

vi.mock('../../src/composables/useSettings.js', () => ({
  useSettings: () => ({
    settings: harness.settings,
    updateLocal: harness.updateLocal,
  }),
}))

vi.mock('../../src/composables/useBlobCache.js', () => ({
  stats: vi.fn(async () => ({ count: 0, bytes: 0 })),
  clearCache: vi.fn(async () => {}),
}))

import App from '../../src/App.vue'
import AppHeader from '../../src/components/AppHeader.vue'
import UploadDialog from '../../src/components/UploadDialog.vue'
import Auth from '../../src/views/Auth.vue'
import Gallery from '../../src/views/Gallery.vue'
import MyRoms from '../../src/views/MyRoms.vue'
import Admin from '../../src/views/Admin.vue'

const GB = 1024 ** 3
const MB = 1024 ** 2

beforeEach(() => {
  vi.clearAllMocks()
  harness.route = reactive({ name: 'Gallery', fullPath: '/', meta: {}, query: {} })
  harness.auth = {
    user: ref({ id: 2, username: 'player1', role: 'user', usedBytes: 0, quotaBytes: 0 }),
    isAuthed: ref(true),
    isAdmin: ref(false),
    loading: ref(false),
    login: vi.fn(async () => ({ id: 2, username: 'player1', role: 'user' })),
    register: vi.fn(async () => ({ id: 3, username: 'newbie', role: 'user' })),
    logout: vi.fn(async () => {}),
    refresh: vi.fn(async () => {}),
  }
  harness.settings = ref({
    siteTitle: '像素游戏厅',
    siteSubtitle: 'Pixel Arcade 在线怀旧游戏厅',
    registrationEnabled: true,
    defaultUserQuotaBytes: 0,
    netplayEnabled: true,
    guestPlayEnabled: false,
    allowUserPublicUpload: false,
    maxUploadBytes: 100 * MB,
  })
  harness.api.romsMine.mockResolvedValue({ roms: [] })
  harness.api.romsPublic.mockResolvedValue({ roms: [] })
  harness.api.romsTrash.mockResolvedValue({ roms: [] })
  harness.api.adminSettings.mockResolvedValue({
    siteTitle: '像素游戏厅',
    siteSubtitle: 'Pixel Arcade 在线怀旧游戏厅',
    registrationEnabled: true,
    defaultUserQuotaBytes: 500 * MB,
    netplayEnabled: '1',
    guestPlayEnabled: '0',
    allowUserPublicUpload: '0',
  })
  harness.api.adminStats.mockResolvedValue({
    userCount: 2,
    adminCount: 1,
    disabledUserCount: 0,
    romCount: 0,
    publicRomCount: 0,
    activeRoomCount: 0,
    onlineRoomCount: 0,
    totalUsedBytes: 0,
    saveCount: 0,
  })
  harness.api.adminUsers.mockResolvedValue({ users: [] })
  harness.api.adminRoms.mockResolvedValue({ roms: [] })
})

describe('Pixel Arcade Rebranding, Registration Toggle & Public Storage Quota UI', () => {
  test('renders Pixel Arcade footer branding and dynamic first-character brand orb in AppHeader & Auth', async () => {
    const headerWrapper = mount(AppHeader, {
      global: {
        components: {
          RouterLink: RouterLinkStub,
        },
        stubs: {
          ChangePasswordDialog: { render: () => null },
        },
      },
    })
    const authWrapper = mount(Auth)
    expect(headerWrapper.get('.orb-brand').text()).toBe('像')
    expect(authWrapper.get('.orb-brand').text()).toBe('像')

    harness.settings.value = { ...harness.settings.value, siteTitle: '街机乐园' }
    await nextTick()
    expect(headerWrapper.get('.orb-brand').text()).toBe('街')
    expect(authWrapper.get('.orb-brand').text()).toBe('街')

    harness.settings.value = { ...harness.settings.value, siteTitle: '像素游戏厅' }
    await nextTick()

    const appWrapper = mount(App, {
      global: {
        components: {
          RouterLink: RouterLinkStub,
          RouterView: { render: () => null },
        },
        stubs: {
          AppHeader: { render: () => null },
        },
      },
    })
    const footerText = appWrapper.get('.app-footer').text()
    expect(footerText).toBe('像素游戏厅 · v1.0 · 由 abcdshiwo 维护 · 开源许可')
    expect(appWrapper.get('.app-footer .footer-link').attributes('href')).toBe(
      'https://github.com/abcdshiwo/pixel-arcade/blob/main/THIRD_PARTY_NOTICES.md',
    )
    expect(footerText).not.toContain('童年游戏厅')
    expect(footerText).not.toContain('YiZe')

    appWrapper.unmount()
    headerWrapper.unmount()
    authWrapper.unmount()
  })

  test('AppHeader restores focus to user chip when ChangePasswordDialog closes', async () => {
    const headerWrapper = mount(AppHeader, {
      attachTo: document.body,
      global: {
        components: { RouterLink: RouterLinkStub },
        stubs: {
          ChangePasswordDialog: {
            template: '<div data-testid="cp-stub"><button data-testid="cp-close" @click="$emit(\'close\')">close</button></div>',
          },
        },
      },
    })

    await headerWrapper.get('.user-chip').trigger('click')
    await nextTick()
    const items = headerWrapper.findAll('[role="menuitem"]')
    await items[0].trigger('click')
    await nextTick()

    await headerWrapper.get('[data-testid="cp-close"]').trigger('click')
    await nextTick()
    await nextTick()

    expect(document.activeElement).toBe(headerWrapper.get('.user-chip').element)
    headerWrapper.unmount()
  })

  test('hides register switch in Auth (clamping mode to login) and switches Gallery CTA to /auth when registrationEnabled is false', async () => {
    harness.auth.isAuthed.value = false
    harness.auth.user.value = null
    harness.route.query = { mode: 'register' }
    harness.settings.value = { ...harness.settings.value, registrationEnabled: false }

    const authWrapper = mount(Auth)
    expect(authWrapper.find('[data-testid="auth-mode-seg"]').exists()).toBe(false)
    expect(authWrapper.find('.foot-tip').exists()).toBe(false)
    expect(authWrapper.text()).not.toContain('创建账号')
    expect(authWrapper.get('.btn-submit').text()).toBe('登录')

    const inputs = authWrapper.findAll('input')
    await inputs[0].setValue('existing_user')
    await inputs[1].setValue('secret123')
    await authWrapper.get('form').trigger('submit.prevent')
    await flushPromises()
    expect(harness.auth.login).toHaveBeenCalledWith('existing_user', 'secret123')
    expect(harness.auth.register).not.toHaveBeenCalled()

    const galleryWrapper = mount(Gallery, {
      global: { stubs: { RouterLink: RouterLinkStub } },
    })
    await flushPromises()
    const ctaLink = galleryWrapper.findComponent(RouterLinkStub)
    expect(ctaLink.props('to')).toBe('/auth')
    expect(ctaLink.text()).toBe('登录')

    harness.settings.value = { ...harness.settings.value, registrationEnabled: true }
    await nextTick()
    expect(galleryWrapper.findComponent(RouterLinkStub).props('to')).toBe('/auth?mode=register')
    expect(galleryWrapper.findComponent(RouterLinkStub).text()).toBe('注册')

    authWrapper.unmount()
    galleryWrapper.unmount()
  })

  test('MyRoms renders GB-formatted storage quota bar for non-admin users and hides it for admins or unlimited quota', async () => {
    harness.api.romsMine.mockResolvedValue({
      roms: [
        {
          id: 10,
          title: '恶魔城月下夜想曲',
          platform: 'psx',
          fileName: 'sotn.chd',
          fileSize: 1.5 * GB,
          isPublic: false,
          compatStatus: 'unverified',
          publicationMode: 'manual',
          createdAt: 1710000000,
        },
      ],
      usedBytes: 1.5 * GB,
      quotaBytes: 2 * GB,
    })

    const myWrapper = mount(MyRoms, {
      global: { stubs: { UploadDialog: true } },
    })
    await flushPromises()

    const bar = myWrapper.get('[data-testid="my-quota-bar"]')
    expect(bar.text()).toContain('存储空间：已用 1.50 GB / 2.00 GB')
    expect(bar.text()).toContain('75%')
    expect(myWrapper.text()).toContain('1.50 GB')

    // Admin users are exempt from quota display
    harness.auth.isAdmin.value = true
    harness.auth.user.value = { id: 1, username: 'admin', role: 'admin' }
    await nextTick()
    expect(myWrapper.find('[data-testid="my-quota-bar"]').exists()).toBe(false)

    myWrapper.unmount()
  })

  test('UploadDialog displays quota bar, blocks submit when queued files exceed remaining quota, and allows upload within quota', async () => {
    harness.api.romsMine.mockResolvedValue({
      roms: [],
      usedBytes: 95 * MB,
      quotaBytes: 100 * MB,
    })
    const uploadHandler = vi.fn(async () => ({ id: 88, title: 'contra', platform: 'nes', fileName: 'contra.nes' }))

    const wrapper = mount(UploadDialog, {
      global: { stubs: { teleport: true } },
      props: { uploadHandler },
    })
    await flushPromises()

    expect(wrapper.get('[data-testid="upload-quota-bar"]').text()).toContain('存储空间：已用 95.0 MB / 100.0 MB')

    // Enqueue 8 MB file -> exceeds remaining 5 MB quota!
    const bigPayload = new Uint8Array(8 * MB)
    const overFile = new File([bigPayload], 'big.nes', { type: 'application/octet-stream' })
    await wrapper.get('.drop').trigger('drop', {
      dataTransfer: { files: [overFile] },
    })

    const submitBtn = wrapper.get('[data-testid="upload-submit-btn"]')
    expect(submitBtn.attributes('disabled')).toBeDefined()
    expect(wrapper.get('[data-testid="upload-error"]').text()).toContain('超出剩余存储配额')

    await submitBtn.trigger('click')
    await flushPromises()
    expect(uploadHandler).not.toHaveBeenCalled()

    // Clear queue and drop a 2 MB file -> fits inside remaining 5 MB quota!
    await wrapper.get('[aria-label="移除"]').trigger('click')
    const smallFile = new File([new Uint8Array(2 * MB)], 'contra.nes', { type: 'application/octet-stream' })
    await wrapper.get('.drop').trigger('drop', {
      dataTransfer: { files: [smallFile] },
    })

    expect(wrapper.find('[data-testid="upload-error"]').exists()).toBe(false)
    expect(wrapper.get('[data-testid="upload-submit-btn"]').attributes('disabled')).toBeUndefined()

    await wrapper.get('[data-testid="upload-submit-btn"]').trigger('click')
    await flushPromises()
    expect(uploadHandler).toHaveBeenCalledTimes(1)
    expect(harness.auth.refresh).toHaveBeenCalledTimes(1)

    wrapper.unmount()
  })

  test('Admin view manages registrationEnabled, defaultUserQuotaBytes, and per-user custom quotaBytes', async () => {
    harness.auth.isAdmin.value = true
    harness.auth.user.value = { id: 1, username: 'admin', role: 'admin' }
    harness.api.adminUsers.mockResolvedValue({
      users: [
        { id: 1, username: 'admin', role: 'admin', usedBytes: 3 * GB, quotaBytes: null, createdAt: 1710000000 },
        { id: 2, username: 'alice', role: 'user', usedBytes: 1.25 * GB, quotaBytes: 2 * GB, createdAt: 1710000100 },
      ],
    })
    harness.api.adminUpdateSettings.mockImplementation(async (patch) => patch)
    harness.api.adminUpdateUser.mockImplementation(async (id, patch) => ({ id, ...patch }))

    const wrapper = mount(Admin, {
      global: { stubs: { UploadDialog: true } },
    })
    await flushPromises()

    // Site settings tab: verify initial load & update
    const quotaInput = wrapper.get('[data-testid="admin-default-quota-input"]')
    expect(Number(quotaInput.element.value)).toBe(500)

    const regToggle = wrapper.get('[data-testid="admin-registration-toggle"]')
    expect(regToggle.element.checked).toBe(true)

    await regToggle.setValue(false)
    await quotaInput.setValue('1024')
    await wrapper.get('[data-testid="admin-save-site-btn"]').trigger('click')
    await flushPromises()

    expect(harness.api.adminUpdateSettings).toHaveBeenCalledWith(
      expect.objectContaining({
        registrationEnabled: false,
        defaultUserQuotaBytes: 1024 * MB,
      }),
    )

    // Switch to Users tab -> verify 已用空间 / 配额 display & custom quota update
    const segBtns = wrapper.findAll('.admin-seg .seg-btn')
    await segBtns[1].trigger('click')
    await nextTick()

    const aliceRow = wrapper.get('[data-testid="admin-user-row-2"]')
    expect(aliceRow.get('[data-testid="admin-user-quota-cell"]').text()).toContain('1.25 GB / 2.00 GB')

    await aliceRow.get('[data-testid="admin-user-quota-edit"]').trigger('click')
    const userQuotaInput = aliceRow.get('[data-testid="admin-user-quota-input"]')
    await userQuotaInput.setValue('4096')
    await aliceRow.get('[data-testid="admin-user-quota-save"]').trigger('click')
    await flushPromises()

    expect(harness.api.adminUpdateUser).toHaveBeenCalledWith(2, { quotaBytes: 4096 * MB })
    expect(aliceRow.get('[data-testid="admin-user-quota-cell"]').text()).toContain('1.25 GB / 4.00 GB')

    wrapper.unmount()
  })
})
