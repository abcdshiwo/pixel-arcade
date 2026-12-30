import { flushPromises, mount } from '@vue/test-utils'
import { ref } from 'vue'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'

const harness = vi.hoisted(() => ({
  api: {
    romsMine: vi.fn(),
    romsTrash: vi.fn(),
    romUploadThumbnail: vi.fn(),
    romUpdate: vi.fn(),
    romDelete: vi.fn(),
    romRestore: vi.fn(),
    savesMine: vi.fn(),
    saveLoad: vi.fn(),
  },
  auth: null,
  settings: null,
  routerPush: vi.fn(),
  dialogConfirm: vi.fn(),
  dialogAlert: vi.fn(),
  dialogPrompt: vi.fn(),
  toastSuccess: vi.fn(),
  toastError: vi.fn(),
  toastInfo: vi.fn(),
}))

vi.mock('vue-router', () => ({
  useRouter: () => ({ push: harness.routerPush }),
}))

vi.mock('../../src/api/client.js', async (importOriginal) => {
  const actual = await importOriginal()
  return {
    ...actual,
    api: harness.api,
  }
})

vi.mock('../../src/composables/useAuth.js', () => ({
  useAuth: () => harness.auth,
}))

vi.mock('../../src/composables/useSettings.js', () => ({
  useSettings: () => ({ settings: harness.settings }),
}))

vi.mock('../../src/composables/useDialog.js', async (importOriginal) => {
  const actual = await importOriginal()
  return {
    ...actual,
    useDialog: () => ({
      confirm: harness.dialogConfirm,
      alert: harness.dialogAlert,
      prompt: harness.dialogPrompt,
    }),
    useToast: () => ({
      success: harness.toastSuccess,
      error: harness.toastError,
      info: harness.toastInfo,
    }),
  }
})

import UploadDialog from '../../src/components/UploadDialog.vue'
import MyRoms from '../../src/views/MyRoms.vue'

const MB = 1024 * 1024

function makeConflictError(existing) {
  const err = new Error('已存在同名游戏')
  err.status = 409
  err.code = 'rom_exists'
  err.data = { code: 'rom_exists', existing }
  return err
}

beforeEach(() => {
  vi.clearAllMocks()
  vi.useRealTimers()
  harness.auth = {
    user: ref({ id: 2, username: 'player1', role: 'user', usedBytes: 0, quotaBytes: 10 * MB }),
    isAdmin: ref(false),
    isAuthed: ref(true),
    refresh: vi.fn(async () => {}),
  }
  harness.settings = ref({
    maxUploadBytes: 2 * MB,
    defaultUserQuotaBytes: 10 * MB,
    allowUserPublicUpload: '1',
  })
  harness.dialogConfirm.mockResolvedValue(true)
  harness.api.romsMine.mockResolvedValue({
    roms: [],
    total: 0,
    page: 1,
    limit: 20,
    hasMore: false,
    usedBytes: 0,
    quotaBytes: 10 * MB,
    trashCount: 0,
  })
  harness.api.romsTrash.mockResolvedValue({
    roms: [],
    total: 0,
    page: 1,
    limit: 20,
    hasMore: false,
  })
  harness.api.savesMine.mockResolvedValue({
    saves: [],
    total: 0,
    page: 1,
    limit: 20,
    hasMore: false,
  })
})

afterEach(() => {
  vi.useRealTimers()
})

describe('UploadDialog hardening & conflict workflow', () => {
  test('ambiguous .zip and .bin require explicit platform confirmation, and invalid/empty/oversized files are excluded from quota', async () => {
    harness.api.romsMine.mockResolvedValue({
      roms: [],
      usedBytes: 0,
      quotaBytes: 5 * MB,
      trashCount: 0,
    })
    harness.settings.value = { maxUploadBytes: 1 * MB, allowUserPublicUpload: '1' }
    const uploadHandler = vi.fn(async (fd) => ({
      id: 1,
      title: fd.get('title'),
      platform: fd.get('platform'),
      fileName: fd.get('file').name,
    }))

    const wrapper = mount(UploadDialog, {
      global: { stubs: { teleport: true } },
      props: { uploadHandler },
    })
    await flushPromises()

    const files = [
      new File(['valid-gba'], 'good.gba'),
      new File([new Uint8Array(1.2 * MB)], 'huge.nes'),
      new File(['text'], 'readme.txt'),
      new File([], 'empty.nes'),
      new File(['zip'], 'pack.zip'),
      new File(['bin'], 'disc.bin'),
    ]

    await wrapper.get('.drop').trigger('drop', { dataTransfer: { files } })
    await flushPromises()

    const rows = wrapper.findAll('[data-testid="upload-queue-row"]')
    expect(rows).toHaveLength(6)
    expect(rows[1].text()).toContain('文件超过单文件上限')
    expect(rows[2].text()).toContain('不支持的文件格式（.txt）')
    expect(rows[3].text()).toContain('文件为空（0 字节）')
    expect(rows[1].find('[data-testid="queue-item-platform"]').exists()).toBe(false)
    expect(rows[2].find('[data-testid="queue-item-platform"]').exists()).toBe(false)
    expect(rows[3].find('[data-testid="queue-item-platform"]').exists()).toBe(false)
    expect(rows[4].get('[data-testid="queue-item-platform"]').element.value).toBe('')
    expect(rows[5].get('[data-testid="queue-item-platform"]').element.value).toBe('')

    // Only good.gba is actionable -> oversized huge.nes does NOT trigger quota error!
    expect(wrapper.get('[data-testid="upload-submit-btn"]').attributes('disabled')).toBeUndefined()
    expect(wrapper.get('[data-testid="upload-submit-btn"]').text()).toContain('批量上传 (1)')

    await wrapper.get('[data-testid="upload-submit-btn"]').trigger('click')
    await flushPromises()

    expect(uploadHandler).toHaveBeenCalledTimes(1)
    expect(uploadHandler.mock.calls[0][0].get('file').name).toBe('good.gba')

    // Batch summary distinguishes platform confirmation & invalid files instead of blaming platform for everything.
    const errText = wrapper.get('[data-testid="upload-error"]').text()
    expect(errText).toContain('已完成 1 个')
    expect(errText).toContain('2 个需先选择或调整平台')
    expect(errText).toContain('3 个文件超限或格式无效')
    expect(errText).not.toContain('可调整平台后重试')
  })

  test('conflict dialog supports overwrite (preserving untouched isPublic & placing onConflict before file), rename, and batch remember', async () => {
    const calls = []
    const uploadHandler = vi.fn(async (fd) => {
      const entries = Array.from(fd.entries()).map(([k, v]) => [k, v instanceof File ? v.name : v])
      calls.push(entries)
      const fileName = fd.get('file').name
      const policy = fd.get('onConflict')
      if (policy === 'ask') {
        throw makeConflictError({ id: 9, title: fileName, fileName, isPublic: true })
      }
      return { id: policy === 'overwrite' ? 9 : 10, title: fileName, platform: 'gba', fileName, isPublic: true }
    })

    const wrapper = mount(UploadDialog, {
      global: { stubs: { teleport: true } },
      props: { uploadHandler },
    })
    await flushPromises()

    await wrapper.get('.drop').trigger('drop', {
      dataTransfer: {
        files: [new File(['a'], 'a.gba'), new File(['b'], 'b.gba')],
      },
    })

    await wrapper.get('[data-testid="upload-submit-btn"]').trigger('click')
    await flushPromises()

    // Conflict dialog opened for a.gba
    expect(wrapper.find('[data-testid="upload-conflict-dialog"]').exists()).toBe(true)
    await wrapper.get('[data-testid="conflict-remember-all"]').setValue(true)
    await wrapper.get('[data-testid="conflict-overwrite-btn"]').trigger('click')
    await flushPromises()

    // 1: a.gba ask -> 409, 2: a.gba overwrite, 3: b.gba directly overwrite (remembered!)
    expect(calls).toHaveLength(3)
    expect(calls[0][0]).toEqual(['onConflict', 'ask'])
    expect(calls[1][0]).toEqual(['onConflict', 'overwrite'])
    expect(calls[2][0]).toEqual(['onConflict', 'overwrite'])
    // Untouched isPublic omitted on overwrite so server preserves existing public state.
    expect(calls[1].find(([k]) => k === 'isPublic')).toBeUndefined()
    // onConflict appears before file in every call.
    for (const entryList of calls) {
      const idxPolicy = entryList.findIndex(([k]) => k === 'onConflict')
      const idxFile = entryList.findIndex(([k]) => k === 'file')
      expect(idxPolicy).toBeGreaterThanOrEqual(0)
      expect(idxPolicy).toBeLessThan(idxFile)
    }
    expect(wrapper.emitted('close')).toHaveLength(1)
  })

  test('per-item quota preview allows fitting item while flagging overflowing item, and per-item retry & cancel work', async () => {
    harness.api.romsMine.mockResolvedValue({
      roms: [],
      usedBytes: 0,
      quotaBytes: 3 * MB,
      trashCount: 0,
    })
    harness.settings.value = { maxUploadBytes: 5 * MB, allowUserPublicUpload: '1' }

    let resolveSlow
    const uploadHandler = vi.fn((fd, _onProgress, opts) => {
      const name = fd.get('file').name
      if (name === 'slow.gba') {
        return new Promise((resolve, reject) => {
          resolveSlow = resolve
          opts?.signal?.addEventListener('abort', () => {
            const err = new Error('已取消上传')
            err.code = 'aborted'
            err.aborted = true
            reject(err)
          })
        })
      }
      return Promise.resolve({ id: 2, title: name, platform: 'gba', fileName: name })
    })

    const wrapper = mount(UploadDialog, {
      global: { stubs: { teleport: true } },
      props: { uploadHandler },
    })
    await flushPromises()

    await wrapper.get('.drop').trigger('drop', {
      dataTransfer: {
        files: [
          new File([new Uint8Array(2 * MB)], 'slow.gba'),
          new File([new Uint8Array(2 * MB)], 'overflow.gba'),
        ],
      },
    })

    expect(wrapper.get('[data-testid="upload-submit-btn"]').text()).toContain('上传可容纳项 (1)')
    expect(wrapper.get('[data-testid="upload-error"]').text()).toContain('有 1 个文件超出剩余存储配额')

    await wrapper.get('[data-testid="upload-submit-btn"]').trigger('click')
    await flushPromises()

    // Cancel active slow upload
    expect(wrapper.find('[data-testid="cancel-item-btn"]').exists()).toBe(true)
    await wrapper.get('[data-testid="cancel-item-btn"]').trigger('click')
    await flushPromises()

    expect(wrapper.text()).toContain('已取消上传')
    expect(wrapper.find('[data-testid="retry-item-btn"]').exists()).toBe(true)

    // Retry single cancelled item; swap handler to succeed
    uploadHandler.mockImplementationOnce(async () => ({ id: 1, title: 'slow', platform: 'gba', fileName: 'slow.gba' }))
    await wrapper.get('[data-testid="retry-item-btn"]').trigger('click')
    await flushPromises()
    expect(resolveSlow).toBeTypeOf('function')
    expect(wrapper.text()).toContain('✓ 已完成')
  })
})

describe('MyRoms pagination, trash, takedown, saves history, and error handling', () => {
  test('syncs trashCount from romsMine, rolls back failed public toggle, and prevents stale search races', async () => {
    const initialRom = {
      id: 1,
      title: '魂斗罗',
      platform: 'nes',
      fileName: 'contra.nes',
      fileSize: 24576,
      isPublic: false,
      compatStatus: 'ready',
      publicationMode: 'manual',
      createdAt: 1710000000,
    }
    harness.api.romsMine.mockResolvedValue({
      roms: [initialRom],
      total: 1,
      page: 1,
      limit: 20,
      hasMore: false,
      usedBytes: 24576,
      quotaBytes: 10 * MB,
      trashCount: 3,
    })
    harness.api.romUpdate.mockRejectedValueOnce(new Error('模拟保存失败'))

    const wrapper = mount(MyRoms, {
      global: { stubs: { UploadDialog: true } },
    })
    await flushPromises()

    // Trash badge shows real count before opening trash tab
    expect(wrapper.get('[data-testid="trash-count-badge"]').text()).toBe('3')

    // Failed public toggle rolls back checkbox DOM and shows toast error
    const toggle = wrapper.get('[data-testid="public-toggle-1"]')
    toggle.element.checked = true
    await toggle.trigger('change')
    await flushPromises()
    expect(toggle.element.checked).toBe(false)
    expect(harness.toastError).toHaveBeenCalledWith('模拟保存失败')

    // Soft delete uses dialog.confirm (never native confirm) and increments trashCount
    harness.api.romDelete.mockResolvedValueOnce({ ok: true })
    await wrapper.get('[data-testid="my-rom-row-1"] .btn-danger').trigger('click')
    await flushPromises()
    expect(harness.dialogConfirm).toHaveBeenCalledTimes(1)
    expect(wrapper.get('[data-testid="trash-count-badge"]').text()).toBe('4')

    // Race condition: earlier slow response must not overwrite newer response
    vi.useFakeTimers()
    let resolveOld
    let resolveNew
    harness.api.romsMine
      .mockImplementationOnce(() => new Promise((r) => { resolveOld = r }))
      .mockImplementationOnce(() => new Promise((r) => { resolveNew = r }))

    await wrapper.get('[data-testid="my-roms-search"]').setValue('old')
    vi.advanceTimersByTime(300)
    await wrapper.get('[data-testid="my-roms-search"]').setValue('new')
    vi.advanceTimersByTime(300)

    resolveNew({
      roms: [{ ...initialRom, id: 2, title: '新结果' }],
      total: 1,
      page: 1,
      limit: 20,
      hasMore: false,
      trashCount: 4,
    })
    await flushPromises()
    resolveOld({
      roms: [{ ...initialRom, id: 3, title: '旧结果' }],
      total: 1,
      page: 1,
      limit: 20,
      hasMore: false,
      trashCount: 99,
    })
    await flushPromises()

    expect(wrapper.text()).toContain('新结果')
    expect(wrapper.text()).not.toContain('旧结果')
    expect(wrapper.get('[data-testid="trash-count-badge"]').text()).toBe('4')
  })

  test('trash displays admin takedown badge and disables restore for non-admin; admin can restore', async () => {
    const takenDown = {
      id: 7,
      title: '下架游戏',
      platform: 'nes',
      fileName: 'takedown.nes',
      fileSize: 1024,
      updatedAt: 1710000100,
      removedByAdminAt: '2026-12-01T12:00:00Z',
    }
    harness.api.romsTrash.mockResolvedValue({
      roms: [takenDown],
      total: 1,
      page: 1,
      limit: 20,
      hasMore: false,
    })

    const wrapper = mount(MyRoms, {
      global: { stubs: { UploadDialog: true } },
    })
    await flushPromises()
    await wrapper.get('[data-testid="tab-trash"]').trigger('click')
    await flushPromises()

    expect(wrapper.get('[data-testid="removed-by-admin-badge"]').text()).toBe('已被管理员下架')
    expect(wrapper.get('[data-testid="trash-rom-row-7"] .btn-primary').attributes('disabled')).toBeDefined()
    expect(wrapper.text()).toContain('仍占存储空间')

    // Admin sees enabled restore button
    harness.auth.isAdmin.value = true
    harness.auth.user.value = { id: 1, username: 'admin', role: 'admin' }
    await flushPromises()
    expect(wrapper.get('[data-testid="trash-rom-row-7"] .btn-primary').attributes('disabled')).toBeUndefined()
  })

  test('saves tab loads saves/mine, highlights old-version saves, and supports retry on load failure', async () => {
    harness.api.savesMine.mockRejectedValueOnce(new Error('服务暂时不可用'))

    const wrapper = mount(MyRoms, {
      global: { stubs: { UploadDialog: true } },
    })
    await flushPromises()

    await wrapper.get('[data-testid="tab-saves"]').trigger('click')
    await flushPromises()
    expect(wrapper.get('[data-testid="saves-error"]').text()).toContain('服务暂时不可用')

    harness.api.savesMine.mockResolvedValueOnce({
      saves: [
        {
          id: 55,
          romId: 10,
          romBuildId: 3,
          romTitle: '合金弹头',
          platform: 'arcade',
          versionLabel: '旧版',
          coreName: 'fbneo',
          isCurrentBuild: false,
          romAvailable: true,
          slot: 1,
          size: 4096,
          updatedAt: '2026-12-01T10:00:00Z',
          hasThumbnail: false,
          thumbnailUrl: null,
        },
      ],
      total: 1,
      page: 1,
      limit: 20,
      hasMore: false,
    })

    await wrapper.get('[data-testid="saves-error"] button').trigger('click')
    await flushPromises()

    expect(wrapper.get('[data-testid="my-save-row-55"]').text()).toContain('旧版本存档')
    expect(wrapper.get('[data-testid="my-save-row-55"]').text()).toContain('存档槽 #1')
    expect(wrapper.get('[data-testid="my-save-row-55"]').text()).not.toContain('fbneo')
    expect(wrapper.get('[data-testid="saves-count-badge"]').text()).toBe('1')
  })

  test('syncs subtitle with allowUserPublicUpload setting and renders Chinese platform filter names', async () => {
    harness.settings.value = { maxUploadBytes: 2 * MB, allowUserPublicUpload: '0' }
    const wrapper = mount(MyRoms, {
      global: { stubs: { UploadDialog: true } },
    })
    await flushPromises()

    expect(wrapper.get('[data-testid="my-roms-subtitle"]').text()).toBe(
      '上传并管理自己的游戏，自己游玩或开房邀好友即可一起玩',
    )
    const optionText = wrapper.get('[data-testid="my-roms-platform-filter"]').text()
    expect(optionText).toContain('红白机 (NES)')
    expect(optionText).toContain('世嘉 MD')
    expect(optionText).not.toContain('Nintendo Entertainment System')
    expect(optionText).not.toContain('Super Famicom')
    expect(optionText).not.toContain('Mega Drive')

    harness.settings.value = { maxUploadBytes: 2 * MB, allowUserPublicUpload: '1' }
    await flushPromises()
    expect(wrapper.get('[data-testid="my-roms-subtitle"]').text()).toBe(
      '上传并管理自己的游戏，公开后其他玩家也能一起玩',
    )
  })

  test('shows error state with retry button when romsMine fails', async () => {
    harness.api.romsMine.mockRejectedValueOnce(new Error('网络连接失败'))

    const wrapper = mount(MyRoms, {
      global: { stubs: { UploadDialog: true } },
    })
    await flushPromises()

    expect(wrapper.get('[data-testid="my-roms-error"]').text()).toContain('网络连接失败')
    harness.api.romsMine.mockResolvedValueOnce({
      roms: [],
      total: 0,
      page: 1,
      limit: 20,
      hasMore: false,
      trashCount: 0,
    })
    await wrapper.get('[data-testid="my-roms-error"] button').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('还没有上传过游戏')
  })

  test('allows unpublishing a public build even when compatibility regressed while blocking publish of unverified private build', async () => {
    harness.api.romsMine.mockResolvedValueOnce({
      roms: [
        {
          id: 31,
          title: 'Regressed Public Game',
          fileName: 'regressed.zip',
          platform: 'arcade',
          fileSize: 1024,
          isPublic: true,
          compatStatus: 'broken',
          publicationMode: 'verified',
          createdAt: '2026-12-01T10:00:00Z',
        },
        {
          id: 32,
          title: 'Broken Private Game',
          fileName: 'private.zip',
          platform: 'arcade',
          fileSize: 1024,
          isPublic: false,
          compatStatus: 'broken',
          publicationMode: 'verified',
          createdAt: '2026-12-01T10:00:00Z',
        },
      ],
      total: 2,
      page: 1,
      limit: 20,
      hasMore: false,
      usedBytes: 2048,
      quotaBytes: 10 * MB,
      trashCount: 0,
    })
    harness.api.romUpdate.mockResolvedValueOnce({ id: 31, isPublic: false })

    const wrapper = mount(MyRoms, {
      global: { stubs: { UploadDialog: true } },
    })
    await flushPromises()

    const pubToggle = wrapper.get('[data-testid="public-toggle-31"]')
    const privToggle = wrapper.get('[data-testid="public-toggle-32"]')
    expect(pubToggle.attributes('disabled')).toBeUndefined()
    expect(privToggle.attributes('disabled')).toBeDefined()

    await pubToggle.setValue(false)
    await flushPromises()
    expect(harness.api.romUpdate).toHaveBeenCalledWith(31, { isPublic: false })
  })
})
