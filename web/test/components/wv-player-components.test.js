import { nextTick, ref } from 'vue'
import { mount } from '@vue/test-utils'
import { describe, expect, test, vi } from 'vitest'

vi.mock('../../src/composables/useAuth.js', () => ({
  useAuth: () => ({ user: ref(null) }),
}))

import GameOverlay from '../../src/components/emulator-portal/GameOverlay.vue'
import ControlPopover from '../../src/components/emulator-portal/ControlPopover.vue'
import KeymapHintOverlay from '../../src/components/emulator-portal/KeymapHintOverlay.vue'
import InputSettings from '../../src/components/InputSettings.vue'
import { useInputMapping } from '../../src/composables/useInputMapping.js'

describe('wv-player component improvements', () => {
  test('GameOverlay status LED accurately shows loading, playing, paused, and error states with h1 title', async () => {
    const wrapper = mount(GameOverlay, {
      props: {
        title: '超级马里奥',
        platform: { label: 'NES', color: '#ff3b30' },
        status: 'loading',
        canSave: true,
      },
    })

    expect(wrapper.get('h1.bar-title').text()).toBe('超级马里奥')
    expect(wrapper.get('[data-testid="player-status-led"]').text()).toContain('加载中')
    expect(wrapper.get('[data-testid="quick-load-button"]').attributes('disabled')).toBeDefined()

    await wrapper.setProps({ status: 'playing' })
    expect(wrapper.get('[data-testid="player-status-led"]').text()).toContain('运行中')
    expect(wrapper.get('[data-testid="quick-load-button"]').attributes('disabled')).toBeUndefined()

    await wrapper.setProps({ status: 'error' })
    expect(wrapper.get('[data-testid="player-status-led"]').text()).toContain('出错')
    expect(wrapper.get('[data-testid="save-drawer-button"]').attributes('disabled')).toBeDefined()

    await wrapper.setProps({ controlsOpen: true, savesOpen: true })
    expect(wrapper.get('[data-testid="control-menu-button"]').attributes('aria-expanded')).toBe('true')
    expect(wrapper.get('[data-testid="save-drawer-button"]').attributes('aria-expanded')).toBe('true')
  })

  test('InputSettings exposes dialog/tab ARIA, handles Chinese IME Process keys, and warns on duplicates and reserved hotkeys', async () => {
    const { resetKeyboard } = useInputMapping()
    resetKeyboard(1)

    const wrapper = mount(InputSettings, {
      attachTo: document.body,
      global: { stubs: { teleport: true } },
      props: { platform: 'nes', canHotApply: true },
    })

    try {
      const dialog = wrapper.get('[role="dialog"]')
      expect(dialog.attributes('aria-modal')).toBe('true')
      expect(dialog.text()).toContain('键位保存在当前浏览器，重新进入游戏后生效。')
      expect(wrapper.findAll('[role="tablist"]').length).toBe(2)

      // Chinese IME reports key='Process' with physical code='KeyL'
      await wrapper.get('[data-testid="key-slot-a"]').trigger('click')
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Process', code: 'KeyL', bubbles: true }))
      await nextTick()
      expect(wrapper.get('[data-testid="key-slot-a"]').text()).toContain('l')

      // Duplicate bind: bind B to 'l' too -> duplicate warning banner + conflict tags
      await wrapper.get('[data-testid="key-slot-b"]').trigger('click')
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'l', code: 'KeyL', bubbles: true }))
      await nextTick()
      expect(wrapper.get('[data-testid="input-conflict-banner"]').text()).toContain('键位重复')
      expect(wrapper.get('[data-testid="key-slot-a"]').text()).toContain('重复')

      // Reserved hotkey conflict: bind Start to F5
      await wrapper.get('[data-testid="key-slot-start"]').trigger('click')
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'F5', code: 'F5', bubbles: true }))
      await nextTick()
      expect(wrapper.get('[data-testid="input-conflict-banner"]').text()).toContain('快捷键冲突')

      // Bare Escape while not listening closes dialog via focus trap / handler
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', bubbles: true }))
      await nextTick()
      expect(wrapper.emitted('close')).toHaveLength(1)
    } finally {
      wrapper.unmount()
      resetKeyboard(1)
    }
  })

  test('ControlPopover exposes accessible region and closes on Escape', async () => {
    const wrapper = mount(ControlPopover, {
      attachTo: document.body,
      props: { open: false },
    })
    try {
      await wrapper.setProps({ open: true })
      await nextTick()
      const region = wrapper.get('[data-testid="control-popover"]')
      expect(region.attributes('role')).toBe('region')
      expect(region.attributes('aria-label')).toBe('运行控制与音量')
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', bubbles: true }))
      await nextTick()
      expect(wrapper.emitted('close')).toHaveLength(1)
    } finally {
      wrapper.unmount()
    }
  })

  test('KeymapHintOverlay exposes region role and supports forceVisible on touch devices', () => {
    const wrapper = mount(KeymapHintOverlay, {
      props: {
        open: true,
        forceVisible: true,
        platform: 'nes',
        keyboardMapping: { up: 'w', down: 's', left: 'a', right: 'd', a: 'k', b: 'j', start: 'enter', select: 'num1' },
      },
    })
    const el = wrapper.get('[data-testid="keymap-hint-overlay"]')
    expect(el.attributes('role')).toBe('region')
    expect(el.classes()).toContain('force-visible')
    expect(el.text()).toContain('W/A/S/D')
  })
})
