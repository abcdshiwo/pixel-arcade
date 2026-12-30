import { flushPromises, mount } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'

const harness = vi.hoisted(() => ({
  api: {
    romVersions: vi.fn(),
  },
}))

vi.mock('../../src/api/client.js', () => ({ api: harness.api }))

import VersionPickerDialog from '../../src/components/VersionPickerDialog.vue'

const wrappers = []

function mountDialog(rom = { id: 1, title: 'Metal Slug', localizedTitle: { zh: '合金弹头', en: 'Metal Slug' } }) {
  const wrapper = mount(VersionPickerDialog, {
    props: { rom },
    attachTo: document.body,
    global: {
      stubs: { Teleport: true },
    },
  })
  wrappers.push(wrapper)
  return wrapper
}

beforeEach(() => {
  vi.clearAllMocks()
})

afterEach(() => {
  while (wrappers.length) wrappers.pop().unmount()
})

describe('VersionPickerDialog', () => {
  test('renders error state with retry and recovers with version list', async () => {
    harness.api.romVersions.mockRejectedValueOnce(
      Object.assign(new Error('网络连接失败'), { code: 'network_error', status: 0 }),
    )
    const wrapper = mountDialog()
    await flushPromises()

    expect(wrapper.get('[role="alert"]').text()).toContain('网络连接失败')

    harness.api.romVersions.mockResolvedValueOnce({
      versions: [
        { id: 1, parentRomId: null, versionLabel: 'World', coreName: 'fbneo' },
        { id: 2, parentRomId: 1, versionLabel: 'Plus', coreName: 'fbneo' },
      ],
    })
    await wrapper.get('.retry-btn').trigger('click')
    await flushPromises()

    const rows = wrapper.findAll('.row')
    expect(rows).toHaveLength(2)
    expect(rows[0].text()).toContain('原版 · World')
    expect(rows[1].text()).toContain('Plus')

    await rows[1].trigger('click')
    expect(wrapper.emitted('pick')).toEqual([[{ id: 2, parentRomId: 1, versionLabel: 'Plus', coreName: 'fbneo' }]])
  })

  test('renders empty state and closes on Escape via focus trap', async () => {
    harness.api.romVersions.mockResolvedValueOnce({ versions: [] })
    const wrapper = mountDialog()
    await flushPromises()

    expect(wrapper.get('[role="status"]').text()).toContain('暂无可选版本')
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
    expect(wrapper.emitted('close')).toHaveLength(1)
  })
})
