import { mount } from '@vue/test-utils'
import { describe, expect, test } from 'vitest'

import SaveDrawer from '../../src/components/emulator-portal/SaveDrawer.vue'

function sampleSlots() {
  return [
    {
      slot: 0,
      label: '自动存档',
      isAuto: true,
      exists: true,
      size: 16384,
      updatedAt: 1_700_000_000_000,
      source: 'cloud',
      hasThumbnail: false,
      thumbnailUrl: null,
    },
    ...[1, 2, 3, 4, 5].map((slot) => ({
      slot,
      label: `槽位 ${slot}`,
      isAuto: false,
      exists: slot === 1,
      size: slot === 1 ? 32768 : null,
      updatedAt: slot === 1 ? 1_700_000_050_000 : null,
      source: slot === 1 ? 'cloud' : null,
      hasThumbnail: slot === 1,
      thumbnailUrl: slot === 1 ? '/api/saves/7/thumbnail?buildId=41&slot=1&v=1' : null,
    })),
  ]
}

describe('SaveDrawer multi-slot save manager UI', () => {
  test('renders Auto + 5 manual slots, emits slot actions, uses unified copy, and toggles autoSaveOnExit', async () => {
    const wrapper = mount(SaveDrawer, {
      props: {
        open: true,
        slots: sampleSlots(),
        sramInfo: { exists: true, size: 8192, updatedAt: 1_700_000_000_000, source: 'cloud' },
        activeManualSlot: 1,
        autoSaveOnExit: true,
        busySlot: null,
        isAuthenticated: true,
      },
    })

    const cards = wrapper.findAll('[data-testid^="save-slot-card-"]')
    expect(cards).toHaveLength(6)
    expect(wrapper.text()).toContain('自动存档')
    expect(wrapper.text()).toContain('游戏内存档已同步')
    expect(wrapper.text()).toContain('导入至槽位 1')
    expect(wrapper.text()).not.toContain('电池存档')
    expect(wrapper.text()).not.toContain('即时存档')

    // Auto slot has load/export/delete, but no manual overwrite button
    expect(wrapper.find('[data-testid="save-btn-0"]').exists()).toBe(false)
    await wrapper.get('[data-testid="load-btn-0"]').trigger('click')
    expect(wrapper.emitted('load-slot')?.[0]).toEqual([0])

    // Manual slot 1 has save, load, export, delete
    await wrapper.get('[data-testid="save-btn-2"]').trigger('click')
    expect(wrapper.emitted('save-slot')?.[0]).toEqual([2])

    await wrapper.get('[data-testid="export-btn-1"]').trigger('click')
    expect(wrapper.emitted('export-slot')?.[0]).toEqual([1])

    await wrapper.get('[data-testid="delete-btn-1"]').trigger('click')
    expect(wrapper.emitted('delete-slot')?.[0]).toEqual([1])

    // Toggle autoSaveOnExit
    const toggle = wrapper.get('[data-testid="auto-save-toggle"]')
    await toggle.setValue(false)
    expect(wrapper.emitted('update:autoSaveOnExit')?.[0]).toEqual([false])

    // Escape closes drawer via useFocusTrap
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
    expect(wrapper.emitted('close')).toBeTruthy()
  })

  test('renders error retry, pending sync, conflict resolution, SRAM guard, and other version saves', async () => {
    const wrapper = mount(SaveDrawer, {
      props: {
        open: true,
        slots: sampleSlots(),
        sramInfo: { exists: true, pendingSync: true, hasConflict: false },
        activeManualSlot: 1,
        isAuthenticated: true,
        loadError: '网络异常，显示本地缓存',
        pendingCount: 2,
        sramGuard: { active: true, slot: 1, dirtyBytes: new Uint8Array([1, 2, 3]) },
        conflicts: {
          1: {
            slot: 1,
            kind: 'save',
            localRecord: { size: 512, updatedAt: 1_700_000_100_000, bytes: new Uint8Array([1]) },
            cloudMeta: { size: 640, updatedAt: 1_700_000_200_000, deletedAt: null },
            errorMessage: '云端与本地均修改了此槽位，请选择保留哪一份',
          },
        },
        otherVersionSaves: [
          {
            id: 99,
            romId: 7,
            romBuildId: 39,
            slot: 2,
            size: 1024,
            coreName: 'fceumm',
            updatedAt: '2026-12-30T10:00:00.000Z',
            romAvailable: false,
          },
        ],
      },
    })

    expect(wrapper.get('[data-testid="save-load-error"]').text()).toContain('网络异常')
    await wrapper.get('[data-testid="save-retry-btn"]').trigger('click')
    expect(wrapper.emitted('retry')).toBeTruthy()

    await wrapper.get('[data-testid="save-sync-btn"]').trigger('click')
    expect(wrapper.emitted('sync-pending')).toBeTruthy()

    await wrapper.get('[data-testid="sram-overwrite-btn"]').trigger('click')
    expect(wrapper.emitted('accept-sram-overwrite')).toBeTruthy()
    await wrapper.get('[data-testid="sram-keep-btn"]').trigger('click')
    expect(wrapper.emitted('reject-sram-overwrite')).toBeTruthy()

    await wrapper.get('[data-testid="conflict-keep-local-1"]').trigger('click')
    expect(wrapper.emitted('resolve-conflict')?.[0]).toEqual([1, 'local'])
    await wrapper.get('[data-testid="conflict-keep-cloud-1"]').trigger('click')
    expect(wrapper.emitted('resolve-conflict')?.[1]).toEqual([1, 'cloud'])
    await wrapper.get('[data-testid="conflict-export-local-1"]').trigger('click')
    expect(wrapper.emitted('resolve-conflict')?.[2]).toEqual([1, 'export'])

    await wrapper.get('[data-testid="other-saves-toggle"]').trigger('click')
    expect(wrapper.emitted('refresh-other-saves')).toBeTruthy()
    expect(wrapper.get('[data-testid="other-save-99"]').text()).toContain('构建 #39')
    expect(wrapper.get('[data-testid="other-save-99"]').text()).toContain('游戏已下架')

    await wrapper.get('[data-testid="other-export-99"]').trigger('click')
    expect(wrapper.emitted('export-other-save')?.[0]?.[0]?.id).toBe(99)
    await wrapper.get('[data-testid="other-delete-99"]').trigger('click')
    expect(wrapper.emitted('delete-other-save')?.[0]?.[0]?.id).toBe(99)
  })
})
