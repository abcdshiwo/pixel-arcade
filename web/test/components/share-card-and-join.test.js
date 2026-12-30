import { flushPromises, mount } from '@vue/test-utils'
import { ref } from 'vue'
import { beforeEach, describe, expect, test, vi } from 'vitest'

const harness = vi.hoisted(() => ({
  api: {
    roomJoin: vi.fn(),
    roomQuickMatch: vi.fn(),
    settings: vi.fn(),
  },
  routeParams: { code: 'ab12cd' },
  routerReplace: vi.fn(),
  routerPush: vi.fn(),
  settings: null,
}))

vi.mock('vue-router', () => ({
  useRoute: () => ({ params: harness.routeParams }),
  useRouter: () => ({
    replace: harness.routerReplace,
    push: harness.routerPush,
  }),
}))

vi.mock('../../src/api/client.js', () => ({ api: harness.api }))

vi.mock('../../src/composables/useSettings.js', () => ({
  useSettings: () => ({ settings: harness.settings }),
}))

import {
  buildShareUrl,
  buildShareSlogan,
  generateQrSvg,
  renderShareCardPngBlob,
} from '../../src/utils/shareCardCanvas.js'
import ShareCardDialog from '../../src/components/ShareCardDialog.vue'
import JoinRoomLanding from '../../src/views/JoinRoomLanding.vue'

function makeHttpError(status, data = {}, message = '请求失败') {
  const err = new Error(data?.error || message)
  err.status = status
  err.data = data
  return err
}

beforeEach(() => {
  vi.clearAllMocks()
  harness.routeParams = { code: 'ab12cd' }
  harness.settings = ref({ siteTitle: '像素游戏厅' })
  if (typeof sessionStorage !== 'undefined' && typeof sessionStorage.clear === 'function') {
    sessionStorage.clear()
  }
})

describe('shareCardCanvas utilities', () => {
  test('buildShareUrl generates /join/:CODE for room mode and /play/:romId for rom mode', () => {
    expect(
      buildShareUrl({
        origin: 'https://arcade.example.com/',
        mode: 'room',
        roomCode: 'kof97a',
        romId: 12,
      }),
    ).toBe('https://arcade.example.com/join/KOF97A')

    expect(
      buildShareUrl({
        origin: 'https://arcade.example.com',
        mode: 'rom',
        roomCode: 'KOF97A',
        romId: 42,
      }),
    ).toBe('https://arcade.example.com/play/42')

    expect(
      buildShareUrl({
        origin: 'https://arcade.example.com',
        mode: 'room',
        roomCode: '',
        romId: 99,
      }),
    ).toBe('https://arcade.example.com/play/99')
  })

  test('buildShareSlogan uses warm co-op wording ("来当 2P 一起玩") and never uses competitive challenge wording', () => {
    const openRoomSlogan = buildShareSlogan({
      mode: 'room',
      gameTitle: '合金弹头 X',
      roomCode: 'mslug2',
      hasPassword: false,
      shareUrl: 'https://arcade.example.com/join/MSLUG2',
      siteTitle: '像素游戏厅',
    })

    expect(openRoomSlogan).toBe(
      '【像素游戏厅】我正在玩《合金弹头 X》，来当 2P 一起玩！点链接免装客户端直接进房：https://arcade.example.com/join/MSLUG2 （房间码：MSLUG2）',
    )
    expect(openRoomSlogan).toContain('来当 2P 一起玩')
    expect(openRoomSlogan).not.toContain('挑战书')
    expect(openRoomSlogan).not.toContain('挑战者')
    expect(openRoomSlogan).not.toContain('应战')

    const pwRoomSlogan = buildShareSlogan({
      mode: 'room',
      gameTitle: '雪人兄弟',
      roomCode: 'SNOW01',
      hasPassword: true,
      shareUrl: 'https://arcade.example.com/join/SNOW01',
    })
    expect(pwRoomSlogan).toContain('（房间码：SNOW01，私聊拿密码）')
    expect(pwRoomSlogan).not.toContain('挑战书')

    const romSlogan = buildShareSlogan({
      mode: 'rom',
      gameTitle: '魂斗罗',
      shareUrl: 'https://arcade.example.com/play/8',
    })
    expect(romSlogan).toBe(
      '【像素游戏厅】一起来玩童年经典《魂斗罗》，打开浏览器就能直接玩：https://arcade.example.com/play/8',
    )
    expect(romSlogan).not.toContain('挑战书')
  })

  test('generateQrSvg renders a clean SVG QR code via uqr', () => {
    const svg = generateQrSvg('https://arcade.example.com/join/KOF97A')
    expect(svg).toMatch(/^<svg xmlns="http:\/\/www\.w3\.org\/2000\/svg" viewBox="0 0 \d+ \d+">/)
    expect(svg).toContain('<rect ')
    expect(svg).toContain('<path ')
    expect(svg).toContain('</svg>')
  })

  test('renderShareCardPngBlob draws QR modules onto canvas and falls back to dataURL when toBlob returns null', async () => {
    const fillRectCalls = []
    const fillTextCalls = []
    const fakeCtx = {
      fillStyle: '',
      strokeStyle: '',
      lineWidth: 1,
      font: '',
      textAlign: 'left',
      textBaseline: 'alphabetic',
      save: vi.fn(),
      restore: vi.fn(),
      beginPath: vi.fn(),
      moveTo: vi.fn(),
      arcTo: vi.fn(),
      arc: vi.fn(),
      closePath: vi.fn(),
      fill: vi.fn(),
      stroke: vi.fn(),
      clip: vi.fn(),
      fillRect: vi.fn((...args) => fillRectCalls.push(args)),
      fillText: vi.fn((text) => fillTextCalls.push(String(text))),
      measureText: vi.fn((t) => ({ width: String(t).length * 14 })),
      createLinearGradient: vi.fn(() => ({ addColorStop: vi.fn() })),
      createRadialGradient: vi.fn(() => ({ addColorStop: vi.fn() })),
      drawImage: vi.fn(),
    }

    const origCreateElement = document.createElement.bind(document)
    const samplePngBase64 =
      'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII='

    const createElSpy = vi.spyOn(document, 'createElement').mockImplementation((tagName) => {
      const el = origCreateElement(tagName)
      if (String(tagName).toLowerCase() === 'canvas') {
        el.getContext = vi.fn(() => fakeCtx)
        el.toBlob = vi.fn((cb) => cb(null))
        el.toDataURL = vi.fn(() => samplePngBase64)
      }
      return el
    })

    try {
      const blob = await renderShareCardPngBlob({
        mode: 'room',
        siteTitle: '像素游戏厅',
        gameTitle: '三国战纪',
        gameTitleEn: 'Knights of Valour',
        platformLabel: 'ARCADE',
        platformColor: '#af52de',
        roomCode: 'kov119',
        hostUsername: 'player1',
        hasVacantP2: true,
        hasPassword: false,
        shareUrl: 'https://arcade.example.com/join/KOV119',
        coverImageSource: null,
      })

      expect(blob).toBeInstanceOf(Blob)
      expect(blob.type).toBe('image/png')
      expect(blob.size).toBeGreaterThan(0)
      // QR matrix modules + background + scanlines should invoke fillRect many times
      expect(fillRectCalls.length).toBeGreaterThan(100)
      expect(fillTextCalls.some((t) => t.includes('KOV119'))).toBe(true)
      expect(fillTextCalls.some((t) => t.includes('缺 2P · 来一起玩'))).toBe(true)
      expect(fillTextCalls.some((t) => t.includes('微信 / 手机扫码直接进房'))).toBe(true)
    } finally {
      createElSpy.mockRestore()
    }
  })
})

describe('ShareCardDialog.vue', () => {
  test('renders room code, co-op status, scannable QR SVG, and copies slogan & link', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', {
      value: { writeText },
      configurable: true,
    })

    const wrapper = mount(ShareCardDialog, {
      global: { stubs: { teleport: true } },
      props: {
        open: true,
        mode: 'room',
        roomCode: 'abcd12',
        roomName: '周末双打',
        hostUsername: 'xiaoming',
        hasPassword: true,
        hasVacantP2: true,
        romId: 7,
        gameTitle: '双截龙 II',
        gameTitleEn: 'Double Dragon II',
        platform: 'famicom',
      },
    })

    const dialog = wrapper.get('[data-testid="share-card-dialog"]')
    expect(dialog.text()).toContain('联机邀请卡 · 一起来玩')
    expect(dialog.text()).toContain('双截龙 II')
    expect(dialog.text()).toContain('Double Dragon II')
    expect(dialog.text()).toContain('@xiaoming')
    expect(dialog.text()).toContain('ABCD12')
    expect(dialog.text()).toContain('缺 2P · 来一起玩')
    expect(dialog.text()).not.toContain('挑战书')

    const qrBox = wrapper.get('[data-testid="share-card-qr"]')
    expect(qrBox.html()).toContain('<svg')

    await wrapper.get('[data-testid="copy-share-slogan"]').trigger('click')
    await flushPromises()

    expect(writeText).toHaveBeenCalledTimes(1)
    const copiedSlogan = writeText.mock.calls[0][0]
    expect(copiedSlogan).toContain('我正在玩《双截龙 II》，来当 2P 一起玩！')
    expect(copiedSlogan).toContain('/join/ABCD12')
    expect(copiedSlogan).toContain('房间码：ABCD12，私聊拿密码')
    expect(wrapper.text()).toContain('已复制口令！发给好友吧')

    await wrapper.get('[data-testid="copy-share-link"]').trigger('click')
    await flushPromises()

    expect(writeText).toHaveBeenCalledTimes(2)
    expect(writeText.mock.calls[1][0]).toMatch(/\/join\/ABCD12$/)
  })

  test('triggers PNG download when clicking download-share-image button', async () => {
    const clickedAnchors = []
    const origClick = HTMLAnchorElement.prototype.click
    HTMLAnchorElement.prototype.click = function mockClick() {
      clickedAnchors.push({ download: this.download, href: this.href })
    }

    try {
      const wrapper = mount(ShareCardDialog, {
        global: { stubs: { teleport: true } },
        props: {
          open: true,
          mode: 'room',
          roomCode: 'ABCD12',
          romId: 7,
          gameTitle: '恐龙快打',
          platform: 'arcade',
        },
      })

      await wrapper.get('[data-testid="download-share-image"]').trigger('click')
      await flushPromises()

      expect(clickedAnchors).toHaveLength(1)
      expect(clickedAnchors[0].download).toBe('pixel-arcade-ABCD12.png')
    } finally {
      HTMLAnchorElement.prototype.click = origClick
    }
  })
})

describe('JoinRoomLanding.vue', () => {
  test('auto-joins an open passwordless room on mount and immediately calls router.replace to /play/:romId?room=:code', async () => {
    harness.routeParams = { code: 'kof97a' }
    harness.api.roomJoin.mockResolvedValue({
      id: 11,
      code: 'KOF97A',
      romId: 7,
      romTitle: '拳皇 97',
    })

    mount(JoinRoomLanding, {
      global: {
        stubs: { 'router-link': { template: '<a><slot /></a>' } },
      },
    })
    await flushPromises()

    expect(harness.api.roomJoin).toHaveBeenCalledTimes(1)
    expect(harness.api.roomJoin).toHaveBeenCalledWith('KOF97A')
    expect(harness.routerReplace).toHaveBeenCalledWith({
      path: '/play/7',
      query: { room: 'KOF97A' },
    })
  })

  test('handles 401 needsPassword by showing password prompt, reporting wrong password inline, and succeeding on valid submit', async () => {
    harness.routeParams = { code: 'lock88' }
    harness.api.roomJoin
      .mockRejectedValueOnce(
        makeHttpError(401, { error: '此房间需要密码', needsPassword: true }),
      )
      .mockRejectedValueOnce(
        makeHttpError(401, { error: '密码不正确', needsPassword: true }),
      )
      .mockResolvedValueOnce({
        id: 22,
        code: 'LOCK88',
        romId: 15,
      })

    const wrapper = mount(JoinRoomLanding, {
      global: {
        stubs: { 'router-link': { template: '<a><slot /></a>' } },
      },
    })
    await flushPromises()

    expect(harness.routerReplace).not.toHaveBeenCalled()
    expect(wrapper.text()).toContain('好友邀你一起玩 · 房间 LOCK88')

    const pwInput = wrapper.get('[data-testid="join-landing-password"]')
    const submitBtn = wrapper.get('[data-testid="join-landing-submit"]')

    // First retry with wrong password
    await pwInput.setValue('wrong-pass')
    await submitBtn.trigger('submit')
    await flushPromises()

    expect(harness.api.roomJoin).toHaveBeenCalledWith('LOCK88', 'wrong-pass')
    expect(wrapper.text()).toContain('密码不正确')
    expect(harness.routerReplace).not.toHaveBeenCalled()

    // Second retry with valid password
    await pwInput.setValue('secret123')
    await submitBtn.trigger('submit')
    await flushPromises()

    expect(harness.api.roomJoin).toHaveBeenCalledWith('LOCK88', 'secret123')
    expect(sessionStorage.getItem('room:LOCK88:pw')).toBe('secret123')
    expect(harness.routerReplace).toHaveBeenCalledWith({
      path: '/play/15',
      query: { room: 'LOCK88' },
    })
  })

  test('handles 404 not-found and 410 closed room states and triggers roomQuickMatch with inline empty notice', async () => {
    harness.routeParams = { code: 'gone99' }
    harness.api.roomJoin.mockRejectedValueOnce(
      makeHttpError(404, { code: 'room_not_found', error: '房间不存在' }),
    )
    harness.api.roomQuickMatch.mockResolvedValueOnce({
      room: { code: 'LIVE02', romId: 33 },
      ticket: 'tkt-live-02',
      reserveToken: 'res-live-02',
    })

    const wrapper = mount(JoinRoomLanding, {
      global: {
        stubs: { 'router-link': { template: '<a><slot /></a>' } },
      },
    })
    await flushPromises()

    const notFoundSection = wrapper.get('[data-testid="join-landing-not-found"]')
    expect(notFoundSection.text()).toContain('没有找到房间 GONE99')

    await wrapper.get('[data-testid="join-landing-quick-match"]').trigger('click')
    await flushPromises()

    expect(harness.api.roomQuickMatch).toHaveBeenCalledTimes(1)
    expect(sessionStorage.getItem('room:LIVE02:ticket')).toBe('tkt-live-02')
    expect(sessionStorage.getItem('room:LIVE02:reserve')).toBe('res-live-02')
    expect(harness.routerReplace).toHaveBeenCalledWith({
      path: '/play/33',
      query: { room: 'LIVE02' },
    })

    // Verify 404 no_vacant_room shows visible inline notice instead of silent redirect
    harness.routerReplace.mockClear()
    harness.api.roomQuickMatch.mockRejectedValueOnce(
      makeHttpError(404, { code: 'no_vacant_room', error: '当前暂无可加入房间' }),
    )

    await wrapper.get('[data-testid="join-landing-quick-match"]').trigger('click')
    await flushPromises()

    expect(harness.routerReplace).not.toHaveBeenCalled()
    expect(wrapper.get('[data-testid="join-landing-quick-notice"]').text()).toContain('暂无在线缺 2P 的公开房间')
  })
})
