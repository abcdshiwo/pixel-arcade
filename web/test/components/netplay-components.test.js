import { mount } from '@vue/test-utils'
import { nextTick } from 'vue'
import { afterEach, describe, expect, test, vi } from 'vitest'

import RoomPanel from '../../src/components/emulator-portal/RoomPanel.vue'
import VirtualGamepad from '../../src/components/emulator-portal/VirtualGamepad.vue'
import { clearAllToasts } from '../../src/composables/useDialog.js'

afterEach(() => {
  clearAllToasts()
  vi.restoreAllMocks()
})

describe('RoomPanel netplay fixes', () => {
  test('shows manual fallback instead of lying "已复制" when clipboard is unavailable', async () => {
    const origClipboard = navigator.clipboard
    const origExecCommand = document.execCommand
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: undefined })
    document.execCommand = vi.fn(() => false)

    try {
      const wrapper = mount(RoomPanel, {
        props: {
          open: true,
          code: 'ROOM99',
          connected: true,
          isHost: true,
          mePeerId: 'p1',
          peers: { p1: { id: 'p1', username: 'host', isHost: true } },
          chat: [],
        },
      })

      await wrapper.get('[data-testid="copy-room-invite"]').trigger('click')
      await nextTick()

      expect(wrapper.get('[data-testid="copy-room-invite"]').text()).toBe('复制邀请')
      expect(wrapper.find('[data-testid="copy-fallback-box"]').exists()).toBe(true)
      expect(wrapper.get('[data-testid="copy-fallback-box"] input').element.value).toContain('/join/ROOM99')
      wrapper.unmount()
    } finally {
      Object.defineProperty(navigator, 'clipboard', { configurable: true, value: origClipboard })
      document.execCommand = origExecCommand
    }
  })

  test('reflects accurate host/waiting/connecting/streaming/closed statuses', async () => {
    const wrapper = mount(RoomPanel, {
      props: {
        open: true,
        code: 'STAT01',
        connected: true,
        isHost: false,
        hasHost: false,
        streamActive: false,
        roomClosed: false,
        mePeerId: 'g1',
        peers: { g1: { id: 'g1', username: 'guest', isHost: false } },
        chat: [],
      },
    })

    expect(wrapper.get('[data-testid="room-panel-status"]').text()).toBe('等待房主')

    await wrapper.setProps({ hasHost: true, streamActive: false })
    expect(wrapper.get('[data-testid="room-panel-status"]').text()).toBe('画面连接中')

    await wrapper.setProps({ streamActive: true })
    expect(wrapper.get('[data-testid="room-panel-status"]').text()).toBe('已连线')

    await wrapper.setProps({ connected: false })
    expect(wrapper.get('[data-testid="room-panel-status"]').text()).toBe('重连中…')

    await wrapper.setProps({ roomClosed: true })
    expect(wrapper.get('[data-testid="room-panel-status"]').text()).toBe('已结束')
    wrapper.unmount()
  })

  test('switches to ultra-compact mode with collapsible members when keyboard shrinks height', async () => {
    const origH = window.innerHeight
    const origW = window.innerWidth
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: 667 })
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 185 })

    try {
      const wrapper = mount(RoomPanel, {
        props: {
          open: true,
          code: 'KEYB01',
          connected: true,
          isHost: false,
          hasHost: true,
          streamActive: true,
          mePeerId: 'g1',
          peers: { g1: { id: 'g1', username: 'guest', isHost: false } },
          chat: [{ from: 'h1', fromName: 'host', text: 'W'.repeat(90) }],
        },
      })
      await nextTick()

      expect(wrapper.get('.room-panel').classes()).toContain('is-ultra-compact')
      expect(wrapper.find('[data-testid="room-members-toggle"]').exists()).toBe(true)
      expect(wrapper.find('[data-testid="room-chat-input"]').exists()).toBe(true)
      wrapper.unmount()
    } finally {
      Object.defineProperty(window, 'innerWidth', { configurable: true, value: origW })
      Object.defineProperty(window, 'innerHeight', { configurable: true, value: origH })
    }
  })
})

describe('VirtualGamepad mobile & safety fixes', () => {
  test('shows on large landscape touch phones (915x412), updates landscape on rotate, blocks contextmenu, and releases on blur', async () => {
    const origTouch = navigator.maxTouchPoints
    const origW = window.innerWidth
    const origH = window.innerHeight
    const origMatchMedia = window.matchMedia
    Object.defineProperty(navigator, 'maxTouchPoints', { configurable: true, value: 5 })
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: 375 })
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 667 })
    window.matchMedia = vi.fn(() => ({
      matches: true,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    }))

    const events = []
    try {
      const wrapper = mount(VirtualGamepad, {
        attachTo: document.body,
        props: {
          platform: 'nes',
          onButton: (action, btn) => {
            events.push(`${action}:${btn}`)
            return true
          },
        },
      })
      await nextTick()

      // Portrait initially
      expect(wrapper.find('.vpad').exists()).toBe(true)
      expect(wrapper.get('.vpad').classes()).not.toContain('vpad-landscape')

      // Rotate to 915x412 flagship landscape phone — must stay visible and flip landscape class!
      Object.defineProperty(window, 'innerWidth', { configurable: true, value: 915 })
      Object.defineProperty(window, 'innerHeight', { configurable: true, value: 412 })
      window.dispatchEvent(new Event('resize'))
      await nextTick()
      expect(wrapper.find('.vpad').exists()).toBe(true)
      expect(wrapper.get('.vpad').classes()).toContain('vpad-landscape')

      // Long-press contextmenu prevented
      const ctxEvt = new MouseEvent('contextmenu', { bubbles: true, cancelable: true })
      wrapper.get('.vpad').element.dispatchEvent(ctxEvt)
      expect(ctxEvt.defaultPrevented).toBe(true)

      // Hold a face button via elementFromPoint stub, then blur -> must release!
      const btnA = wrapper.get('[data-btn-key="a"]').element
      const origElementFromPoint = document.elementFromPoint
      document.elementFromPoint = vi.fn(() => btnA)
      try {
        await wrapper.get('.face-wrap').trigger('pointerdown', { pointerId: 11, clientX: 10, clientY: 10 })
        expect(events).toContain('down:a')
        window.dispatchEvent(new Event('blur'))
        await nextTick()
        expect(events).toContain('up:a')
      } finally {
        document.elementFromPoint = origElementFromPoint
      }

      wrapper.unmount()
    } finally {
      Object.defineProperty(navigator, 'maxTouchPoints', { configurable: true, value: origTouch })
      Object.defineProperty(window, 'innerWidth', { configurable: true, value: origW })
      Object.defineProperty(window, 'innerHeight', { configurable: true, value: origH })
      window.matchMedia = origMatchMedia
    }
  })
})
