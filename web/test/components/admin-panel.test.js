import { flushPromises, mount } from '@vue/test-utils'
import { nextTick, ref } from 'vue'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'

const h = vi.hoisted(() => ({
  api: {
    adminStats: vi.fn(),
    adminSettings: vi.fn(),
    adminUpdateSettings: vi.fn(),
    adminUsers: vi.fn(),
    adminUpdateUser: vi.fn(),
    adminResetUserPassword: vi.fn(),
    adminRoms: vi.fn(),
    romsTrash: vi.fn(),
    romUpdate: vi.fn(),
    romDelete: vi.fn(),
    romRestore: vi.fn(),
    adminRooms: vi.fn(),
    adminCloseRoom: vi.fn(),
  },
  auth: null,
  updateLocal: vi.fn(),
  routerPush: vi.fn(),
}))

vi.mock('vue-router', () => ({
  useRouter: () => ({ push: h.routerPush }),
}))

vi.mock('../../src/api/client.js', async (importOriginal) => {
  const actual = await importOriginal()
  return { ...actual, api: h.api }
})

vi.mock('../../src/composables/useAuth.js', () => ({
  useAuth: () => h.auth,
}))

vi.mock('../../src/composables/useSettings.js', () => ({
  useSettings: () => ({
    settings: ref({ siteTitle: '像素游戏厅' }),
    updateLocal: h.updateLocal,
  }),
}))

import DialogHost from '../../src/components/DialogHost.vue'
import ToastHost from '../../src/components/ToastHost.vue'
import Admin from '../../src/views/Admin.vue'
import { clearAllToasts, resetDialogsForTest } from '../../src/composables/useDialog.js'

const MB = 1024 * 1024

function makeApiError(status, code, message, data = null) {
  const err = new Error(message)
  err.status = status
  err.code = code
  err.data = data || { code, error: message }
  return err
}

function mountAdminWithHosts() {
  const dialogWrapper = mount(DialogHost, { attachTo: document.body })
  const toastWrapper = mount(ToastHost, { attachTo: document.body })
  const adminWrapper = mount(Admin, {
    attachTo: document.body,
    global: { stubs: { UploadDialog: true } },
  })
  return {
    dialogWrapper,
    toastWrapper,
    adminWrapper,
    cleanup() {
      adminWrapper.unmount()
      dialogWrapper.unmount()
      toastWrapper.unmount()
    },
  }
}

beforeEach(() => {
  vi.clearAllMocks()
  resetDialogsForTest()
  clearAllToasts()
  window.alert = vi.fn(() => { throw new Error('native alert must not be called') })
  window.confirm = vi.fn(() => { throw new Error('native confirm must not be called') })
  window.prompt = vi.fn(() => { throw new Error('native prompt must not be called') })

  h.auth = {
    user: ref({ id: 1, username: 'admin', role: 'admin' }),
    isAdmin: ref(true),
  }
  h.api.adminStats.mockResolvedValue({
    userCount: 12,
    adminCount: 1,
    disabledUserCount: 3,
    romCount: 45,
    publicRomCount: 30,
    activeRoomCount: 4,
    onlineRoomCount: 2,
    totalUsedBytes: 512 * MB,
    saveCount: 19,
  })
  h.api.adminSettings.mockResolvedValue({
    siteTitle: '像素游戏厅',
    siteSubtitle: '一起玩经典游戏',
    registrationEnabled: '1',
    defaultUserQuotaBytes: String(500 * MB),
    netplayEnabled: '1',
    guestPlayEnabled: '0',
    allowUserPublicUpload: '0',
  })
  h.api.adminUsers.mockResolvedValue({ users: [], total: 0, page: 1, limit: 20, hasMore: false })
  h.api.adminRoms.mockResolvedValue({ roms: [], total: 0, page: 1, limit: 20, hasMore: false })
  h.api.romsTrash.mockResolvedValue({ roms: [], total: 0, page: 1, limit: 20, hasMore: false })
  h.api.adminRooms.mockResolvedValue({ rooms: [], total: 0, page: 1, limit: 20, hasMore: false })
})

afterEach(() => {
  vi.restoreAllMocks()
  delete window.alert
  delete window.confirm
  delete window.prompt
  resetDialogsForTest()
  clearAllToasts()
  document.body.innerHTML = ''
})

describe('Admin view refactored panels', () => {
  test('renders server stats, handles load errors with retry, and locks save until settings load', async () => {
    h.api.adminStats.mockRejectedValueOnce(makeApiError(500, 'internal', '统计暂时不可用'))
    h.api.adminSettings.mockRejectedValueOnce(makeApiError(500, 'internal', '读取设置失败'))

    const ctx = mountAdminWithHosts()
    await flushPromises()

    expect(ctx.adminWrapper.find('[data-testid="admin-stats-error"]').text()).toContain('统计暂时不可用')
    expect(ctx.adminWrapper.find('[data-testid="admin-site-load-error"]').text()).toContain('读取设置失败')
    expect(ctx.adminWrapper.find('[data-testid="admin-save-site-btn"]').exists()).toBe(false)

    // Retry both
    await ctx.adminWrapper.get('[data-testid="admin-stats-error"] button').trigger('click')
    await ctx.adminWrapper.get('[data-testid="admin-site-load-error"] button').trigger('click')
    await flushPromises()

    expect(ctx.adminWrapper.get('[data-testid="admin-stat-users"]').text()).toContain('12')
    expect(ctx.adminWrapper.get('[data-testid="admin-stat-rooms"]').text()).toContain('4')
    expect(ctx.adminWrapper.get('[data-testid="admin-stat-storage"]').text()).toContain('512.0 MB')
    expect(ctx.adminWrapper.get('[data-testid="admin-save-site-btn"]').attributes('disabled')).toBeUndefined()

    ctx.cleanup()
  })

  test('shows per-field error for invalid_setting and confirms when changing default quota to 0', async () => {
    h.api.adminUpdateSettings.mockRejectedValueOnce(
      makeApiError(400, 'invalid_setting', '网站名称不能包含非法词', { code: 'invalid_setting', field: 'siteTitle' }),
    )

    const ctx = mountAdminWithHosts()
    await flushPromises()

    await ctx.adminWrapper.get('#admin-site-title').setValue('违禁标题')
    await ctx.adminWrapper.get('[data-testid="admin-save-site-btn"]').trigger('click')
    await flushPromises()

    expect(ctx.adminWrapper.get('[data-testid="admin-field-error-siteTitle"]').text()).toContain('网站名称不能包含非法词')

    // Changing default quota to 0 triggers secondary confirm dialog
    await ctx.adminWrapper.get('#admin-site-title').setValue('像素游戏厅')
    await ctx.adminWrapper.get('[data-testid="admin-default-quota-input"]').setValue('0')
    await ctx.adminWrapper.get('[data-testid="admin-save-site-btn"]').trigger('click')
    await nextTick()

    expect(document.body.textContent).toContain('确认将默认配额设为不限？')
    // Cancel
    document.querySelector('[data-testid="global-dialog-cancel"]').click()
    await flushPromises()
    expect(h.api.adminUpdateSettings).toHaveBeenCalledTimes(1)

    ctx.cleanup()
  })

  test('unsaved site quota draft does not pollute users tab and sub-MB user quota is preserved with KB/MB/GB units', async () => {
    h.api.adminUsers.mockResolvedValue({
      users: [
        { id: 1, username: 'admin', role: 'admin', status: 1, disabled: false, usedBytes: 0, quotaBytes: null, createdAt: '2026-01-01T00:00:00Z' },
        { id: 2, username: 'alice', role: 'user', status: 1, disabled: false, usedBytes: 24592, quotaBytes: 419430, createdAt: '2026-01-02T00:00:00Z' },
        { id: 3, username: 'bob', role: 'user', status: 1, disabled: false, usedBytes: 0, quotaBytes: null, createdAt: '2026-01-03T00:00:00Z' },
      ],
      total: 3,
      page: 1,
      limit: 20,
      hasMore: false,
    })

    const ctx = mountAdminWithHosts()
    await flushPromises()

    // Edit default quota without saving
    await ctx.adminWrapper.get('[data-testid="admin-default-quota-input"]').setValue('999')
    expect(ctx.adminWrapper.get('[data-testid="admin-site-dirty"]').text()).toContain('有未保存的修改')

    // Switch to Users tab -> bob still shows saved 500.0 MB, NOT 999
    await ctx.adminWrapper.get('#tab-users').trigger('click')
    await flushPromises()
    expect(ctx.adminWrapper.get('[data-testid="admin-user-row-3"]').text()).toContain('默认 (500.0 MB)')

    // Edit alice's 419430 B quota and save immediately -> must NOT call API with 0, unit is KB (not KiB)
    const aliceRow = ctx.adminWrapper.get('[data-testid="admin-user-row-2"]')
    await aliceRow.get('[data-testid="admin-user-quota-edit"]').trigger('click')
    const draftVal = aliceRow.get('[data-testid="admin-user-quota-input"]').element.value
    const draftUnit = aliceRow.get('[data-testid="admin-user-quota-unit"]').element.value
    expect(draftVal).not.toBe('0')
    expect(draftUnit).toBe('KB')
    expect(aliceRow.get('[data-testid="admin-user-quota-unit"]').text()).not.toContain('KiB')
    await aliceRow.get('[data-testid="admin-user-quota-save"]').trigger('click')
    await flushPromises()
    expect(h.api.adminUpdateUser).not.toHaveBeenCalled()

    ctx.cleanup()
  })

  test('users tab prevents stale search race, handles reset password dialog, and protects last admin', async () => {
    let resolveFirst
    h.api.adminUsers
      .mockImplementationOnce(() => Promise.resolve({
        users: [
          { id: 2, username: 'alice', role: 'admin', status: 1, disabled: false, usedBytes: 0, quotaBytes: null, createdAt: '2026-01-01T00:00:00Z' },
        ],
        total: 1,
        page: 1,
        limit: 20,
        hasMore: false,
      }))
      .mockImplementationOnce(() => new Promise((resolve) => { resolveFirst = resolve }))
      .mockImplementationOnce(() => Promise.resolve({
        users: [
          { id: 9, username: 'fresh_user', role: 'user', status: 1, disabled: false, usedBytes: 0, quotaBytes: null, createdAt: '2026-01-01T00:00:00Z' },
        ],
        total: 1,
        page: 1,
        limit: 20,
        hasMore: false,
      }))

    h.api.adminResetUserPassword.mockResolvedValue({ ok: true, password: 'OneTime!Password123' })

    const ctx = mountAdminWithHosts()
    await flushPromises()

    await ctx.adminWrapper.get('#tab-users').trigger('click')
    await flushPromises()

    // Last admin protection (stats.adminCount === 1)
    const aliceRow = ctx.adminWrapper.get('[data-testid="admin-user-row-2"]')
    expect(aliceRow.get('[data-testid="admin-user-role-toggle"]').attributes('disabled')).toBeDefined()
    expect(aliceRow.get('[data-testid="admin-user-status-toggle"]').attributes('disabled')).toBeDefined()

    // Trigger two concurrent searches; stale response resolves last
    const searchInput = ctx.adminWrapper.get('[data-testid="admin-users-search"]')
    await searchInput.setValue('stale')
    await searchInput.trigger('keydown.enter')
    await searchInput.setValue('fresh')
    await searchInput.trigger('keydown.enter')
    await flushPromises()

    resolveFirst({
      users: [{ id: 8, username: 'stale_user', role: 'user', status: 1, disabled: false, usedBytes: 0, quotaBytes: null, createdAt: '2026-01-01T00:00:00Z' }],
      total: 1,
      page: 1,
      limit: 20,
      hasMore: false,
    })
    await flushPromises()

    expect(ctx.adminWrapper.text()).toContain('fresh_user')
    expect(ctx.adminWrapper.text()).not.toContain('stale_user')

    // Reset password flow
    await ctx.adminWrapper.get('[data-testid="admin-user-reset-pw"]').trigger('click')
    await nextTick()
    document.querySelector('[data-testid="global-dialog-confirm"]').click()
    await flushPromises()

    const otpInput = document.querySelector('[data-testid="admin-reset-pw-value"]')
    expect(otpInput.value).toBe('OneTime!Password123')

    ctx.cleanup()
  })

  test('games tab supports active, global trash, and removed sub-tabs with restore and purge', async () => {
    h.api.adminRoms.mockImplementation((params = {}) => {
      if (params.status === 'trash') {
        return Promise.resolve({
          roms: [
            {
              id: 12,
              userId: 2,
              owner: { id: 2, username: 'alice' },
              title: 'Alice Trashed',
              platform: 'nes',
              fileName: 'alice_trash.nes',
              fileSize: 8192,
              updatedAt: '2026-01-03T00:00:00Z',
            },
          ],
          total: 1,
          page: 1,
          limit: 20,
          hasMore: false,
        })
      }
      if (params.status === 'removed') {
        return Promise.resolve({
          roms: [
            {
              id: 11,
              userId: 3,
              owner: { id: 3, username: 'bob' },
              title: 'Removed Game',
              platform: 'nes',
              fileName: 'old.nes',
              fileSize: 12345,
              removedByAdminAt: '2026-01-02T00:00:00Z',
              updatedAt: '2026-01-02T00:00:00Z',
            },
          ],
          total: 1,
          page: 1,
          limit: 20,
          hasMore: false,
        })
      }
      return Promise.resolve({
        roms: [
          {
            id: 10,
            userId: 2,
            owner: { id: 2, username: 'alice' },
            title: 'Contra',
            localizedTitle: { zh: '魂斗罗', en: 'Contra' },
            platform: 'nes',
            fileName: 'contra.nes',
            fileSize: 262144,
            isPublic: true,
            compatStatus: 'ready',
            publicationMode: 'curated',
            createdAt: '2026-01-01T00:00:00Z',
          },
        ],
        total: 1,
        page: 1,
        limit: 20,
        hasMore: false,
      })
    })
    h.api.romDelete.mockResolvedValue({ ok: true, mode: 'soft', takenDown: true })
    h.api.romRestore.mockRejectedValue(makeApiError(409, 'rom_exists', '已存在同名在架游戏，无法恢复'))

    const ctx = mountAdminWithHosts()
    await flushPromises()

    await ctx.adminWrapper.get('#tab-roms').trigger('click')
    await flushPromises()

    expect(h.api.adminRoms).toHaveBeenCalledWith(expect.objectContaining({ status: 'active' }), expect.any(Object))
    expect(ctx.adminWrapper.text()).toContain('魂斗罗')
    expect(ctx.adminWrapper.get('[data-testid="admin-rom-takedown"]').text()).toBe('下架')

    await ctx.adminWrapper.get('[data-testid="admin-rom-takedown"]').trigger('click')
    await nextTick()
    document.querySelector('[data-testid="global-dialog-confirm"]').click()
    await flushPromises()
    expect(h.api.romDelete).toHaveBeenCalledWith(10)

    // Switch to global trash tab
    await ctx.adminWrapper.get('[data-testid="admin-roms-tab-trash"]').trigger('click')
    await flushPromises()
    expect(h.api.adminRoms).toHaveBeenCalledWith(expect.objectContaining({ status: 'trash' }), expect.any(Object))
    expect(h.api.romsTrash).not.toHaveBeenCalled()
    expect(ctx.adminWrapper.text()).toContain('Alice Trashed')
    expect(ctx.adminWrapper.text()).toContain('@alice')
    expect(ctx.adminWrapper.text()).toContain('回收站')

    // Switch to removed tab
    await ctx.adminWrapper.get('[data-testid="admin-roms-tab-removed"]').trigger('click')
    await flushPromises()
    expect(h.api.adminRoms).toHaveBeenCalledWith(expect.objectContaining({ status: 'removed' }), expect.any(Object))
    expect(ctx.adminWrapper.text()).toContain('Removed Game')
    expect(ctx.adminWrapper.text()).toContain('@bob')
    expect(ctx.adminWrapper.text()).toContain('已被管理员下架')
    expect(ctx.adminWrapper.text()).toContain('下架时间')

    await ctx.adminWrapper.get('[data-testid="admin-rom-restore"]').trigger('click')
    await flushPromises()
    expect(h.api.romRestore).toHaveBeenCalledWith(11)
    expect(document.body.textContent).toContain('已存在同名在架游戏，无法恢复')

    ctx.cleanup()
  })

  test('shows distinct banners and contextual actions for 401, 403, and network errors with retry', async () => {
    // 401 unauthorized
    h.api.adminStats.mockRejectedValueOnce(makeApiError(401, 'unauthorized', '请先登录'))
    h.api.adminSettings.mockRejectedValueOnce(makeApiError(401, 'unauthorized', '请先登录'))
    const ctx401 = mountAdminWithHosts()
    await flushPromises()
    expect(ctx401.adminWrapper.get('[data-testid="admin-auth-banner"]').text()).toContain('登录状态已失效')
    expect(ctx401.adminWrapper.find('[data-testid="admin-stats-error"]').exists()).toBe(false)
    await ctx401.adminWrapper.get('[data-testid="admin-relogin-btn"]').trigger('click')
    expect(h.routerPush).toHaveBeenCalledWith({ path: '/auth', query: { redirect: '/admin' } })
    ctx401.cleanup()

    // 403 forbidden
    h.routerPush.mockClear()
    h.api.adminStats.mockRejectedValueOnce(makeApiError(403, 'forbidden', '无权访问'))
    h.api.adminSettings.mockRejectedValueOnce(makeApiError(403, 'forbidden', '无权访问'))
    const ctx403 = mountAdminWithHosts()
    await flushPromises()
    expect(ctx403.adminWrapper.get('[data-testid="admin-forbidden-banner"]').text()).toContain('没有管理员权限')
    await ctx403.adminWrapper.get('[data-testid="admin-go-home-btn"]').trigger('click')
    expect(h.routerPush).toHaveBeenCalledWith('/')
    ctx403.cleanup()

    // Network offline + retry all
    h.api.adminStats.mockRejectedValueOnce(makeApiError(0, 'network_error', '网络连接失败，请检查网络后重试'))
    h.api.adminSettings.mockRejectedValueOnce(makeApiError(0, 'network_error', '网络连接失败，请检查网络后重试'))
    const ctxOff = mountAdminWithHosts()
    await flushPromises()
    expect(ctxOff.adminWrapper.get('[data-testid="admin-network-banner"]').text()).toContain('网络连接已中断')
    await ctxOff.adminWrapper.get('[data-testid="admin-banner-retry-btn"]').trigger('click')
    await flushPromises()
    expect(ctxOff.adminWrapper.find('[data-testid="admin-network-banner"]').exists()).toBe(false)
    expect(ctxOff.adminWrapper.get('[data-testid="admin-stat-users"]').text()).toContain('12')
    ctxOff.cleanup()
  })

  test('rooms tab lists rooms and force closes with confirmation', async () => {
    h.api.adminRooms.mockResolvedValue({
      rooms: [
        {
          id: 5,
          code: 'ABCD12',
          name: '一起打魂斗罗',
          isPublic: true,
          allowPlay: true,
          hasPassword: false,
          status: 1,
          closedAt: null,
          createdAt: '2026-01-01T00:00:00Z',
          hostUserId: 2,
          hostUsername: 'alice',
          romId: 10,
          romTitle: '魂斗罗',
          romPlatform: 'nes',
          romIsPublic: true,
          romStatus: 1,
          hostOnline: true,
          onlineCount: 2,
          p2Occupied: true,
          hasVacantP2: false,
        },
      ],
      total: 1,
      page: 1,
      limit: 20,
      hasMore: false,
    })
    h.api.adminCloseRoom.mockResolvedValue({ ok: true, code: 'ABCD12', alreadyClosed: false })

    const ctx = mountAdminWithHosts()
    await flushPromises()

    await ctx.adminWrapper.get('#tab-rooms').trigger('click')
    await flushPromises()

    expect(ctx.adminWrapper.text()).toContain('ABCD12')
    expect(ctx.adminWrapper.text()).toContain('2P 已就位')

    await ctx.adminWrapper.get('[data-testid="admin-room-close-btn"]').trigger('click')
    await nextTick()
    document.querySelector('[data-testid="global-dialog-confirm"]').click()
    await flushPromises()

    expect(h.api.adminCloseRoom).toHaveBeenCalledWith('ABCD12')
    expect(h.api.adminStats).toHaveBeenCalledTimes(2)

    ctx.cleanup()
  })
})
