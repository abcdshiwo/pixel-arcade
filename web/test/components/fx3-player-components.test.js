import { mount } from '@vue/test-utils'
import { describe, expect, test } from 'vitest'

import GameOverlay from '../../src/components/emulator-portal/GameOverlay.vue'
import RoomPanel from '../../src/components/emulator-portal/RoomPanel.vue'
import VirtualGamepad from '../../src/components/emulator-portal/VirtualGamepad.vue'
import SaveDrawer from '../../src/components/emulator-portal/SaveDrawer.vue'

describe('fx3-player component fixes', () => {
  test('GameOverlay hides raw core name, shows password status, disables unusable buttons, and stops keys click bubbling', async () => {
    const parentClick = () => {
      bubbled += 1
    }
    let bubbled = 0
    const Host = {
      components: { GameOverlay },
      data() {
        return { status: 'playing' }
      },
      methods: { parentClick },
      template: `
        <div @click="parentClick">
          <GameOverlay
            title="魂斗罗"
            core-name="FCEUmm"
            :platform="{ label: 'NES', color: '#ff3b30' }"
            :status="status"
            :can-save="true"
            :can-toggle-crt="true"
          />
        </div>
      `,
    }

    const wrapper = mount(Host)
    // Task 9: raw core name must not appear in player topbar
    expect(wrapper.text()).not.toContain('FCEUmm')
    expect(wrapper.find('.bar-core').exists()).toBe(false)

    // Task 7: clicking keys button must not bubble to parent background click handler
    await wrapper.get('.bar-btn-keys').trigger('click')
    expect(bubbled).toBe(0)

    // Task 4: password state shows 需密码 and disables controls except back
    await wrapper.setData({ status: 'password' })
    expect(wrapper.get('[data-testid="player-status-led"]').text()).toContain('需密码')
    expect(wrapper.get('[data-testid="save-drawer-button"]').attributes('disabled')).toBeDefined()
    expect(wrapper.get('[data-testid="quick-load-button"]').attributes('disabled')).toBeDefined()
    expect(wrapper.get('[data-testid="control-menu-button"]').attributes('disabled')).toBeDefined()
    expect(wrapper.get('.bar-btn-keys').attributes('disabled')).toBeDefined()
    expect(wrapper.get('[data-testid="crt-toggle"]').attributes('disabled')).toBeDefined()
    expect(wrapper.get('[aria-label="返回"]').attributes('disabled')).toBeUndefined()

    // Task 4: error state also disables controls except back
    await wrapper.setData({ status: 'error' })
    expect(wrapper.get('[data-testid="player-status-led"]').text()).toContain('出错')
    expect(wrapper.get('[data-testid="control-menu-button"]').attributes('disabled')).toBeDefined()
    expect(wrapper.get('.bar-btn-keys').attributes('disabled')).toBeDefined()
    expect(wrapper.get('[data-testid="crt-toggle"]').attributes('disabled')).toBeDefined()
    expect(wrapper.get('[aria-label="返回"]').attributes('disabled')).toBeUndefined()
  })

  test('RoomPanel provides accessible chat log/input labels and disables invite/share when closed', () => {
    const wrapper = mount(RoomPanel, {
      props: {
        open: true,
        code: 'END123',
        connected: false,
        isHost: false,
        roomClosed: true,
        mePeerId: 'g1',
        peers: { g1: { id: 'g1', username: 'guest', isHost: false } },
        chat: [{ from: 'g1', fromName: 'guest', text: 'hi' }],
      },
    })

    const log = wrapper.get('.rp-log')
    expect(log.attributes('role')).toBe('log')
    expect(log.attributes('aria-label')).toBe('聊天记录')

    const input = wrapper.get('[data-testid="room-chat-input"]')
    expect(input.attributes('aria-label')).toBe('聊天消息')

    expect(wrapper.get('[data-testid="copy-room-invite"]').attributes('disabled')).toBeDefined()
    expect(wrapper.get('[data-testid="open-room-share-card"]').attributes('disabled')).toBeDefined()
    expect(wrapper.get('[data-testid="room-panel-status"]').text()).toContain('已结束')
  })

  test('VirtualGamepad keeps English SELECT/START text with Chinese aria-labels', async () => {
    const origOntouchstart = window.ontouchstart
    const origMaxTouch = navigator.maxTouchPoints
    const origWidth = window.innerWidth
    try {
      Object.defineProperty(window, 'ontouchstart', { configurable: true, value: () => {} })
      Object.defineProperty(navigator, 'maxTouchPoints', { configurable: true, value: 5 })
      Object.defineProperty(window, 'innerWidth', { configurable: true, value: 375 })

      const arcade = mount(VirtualGamepad, { props: { platform: 'arcade' } })
      expect(arcade.get('[data-btn-key="select"]').text()).toBe('SELECT')
      expect(arcade.get('[data-btn-key="select"]').attributes('aria-label')).toBe('投币')
      expect(arcade.get('[data-btn-key="start"]').text()).toBe('START')
      expect(arcade.get('[data-btn-key="start"]').attributes('aria-label')).toBe('开始')
      arcade.unmount()

      const nes = mount(VirtualGamepad, { props: { platform: 'nes' } })
      expect(nes.get('[data-btn-key="select"]').text()).toBe('SELECT')
      expect(nes.get('[data-btn-key="select"]').attributes('aria-label')).toBe('选择')
      expect(nes.get('[data-btn-key="start"]').attributes('aria-label')).toBe('开始')
      nes.unmount()
    } finally {
      Object.defineProperty(window, 'ontouchstart', { configurable: true, value: origOntouchstart })
      Object.defineProperty(navigator, 'maxTouchPoints', { configurable: true, value: origMaxTouch })
      Object.defineProperty(window, 'innerWidth', { configurable: true, value: origWidth })
    }
  })

  test('SaveDrawer formats conflict title with space and hides raw core name in other version saves', async () => {
    const wrapper = mount(SaveDrawer, {
      props: {
        open: true,
        slots: [],
        isAuthenticated: true,
        conflicts: {
          1: {
            slot: 1,
            kind: 'save',
            localRecord: { size: 128, updatedAt: 1_700_000_000_000 },
            cloudMeta: { size: 128, updatedAt: 1_700_000_010_000 },
            errorMessage: '冲突测试',
          },
        },
        otherVersionSaves: [
          {
            id: 1,
            romId: 7,
            romBuildId: 39,
            slot: 2,
            size: 512,
            coreName: 'fceumm',
            updatedAt: '2026-12-30T10:00:00.000Z',
            romAvailable: true,
          },
        ],
      },
    })

    expect(wrapper.get('[data-testid="conflict-card-1"]').text()).toContain('槽位 1 存在版本冲突')
    await wrapper.get('[data-testid="other-saves-toggle"]').trigger('click')
    expect(wrapper.get('[data-testid="other-save-1"]').text()).not.toContain('fceumm')
  })
})
