import { flushPromises, mount } from '@vue/test-utils'
import { nextTick, reactive, ref } from 'vue'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'

const harness = vi.hoisted(() => ({
  api: {
    roomsPublic: vi.fn(),
    roomsMine: vi.fn(),
    romsPublic: vi.fn(),
    romsMine: vi.fn(),
    roomCreate: vi.fn(),
    roomUpdate: vi.fn(),
    roomClose: vi.fn(),
    roomJoin: vi.fn(),
    roomQuickMatch: vi.fn(),
  },
  isAuthed: null,
  user: null,
  route: null,
  routerPush: vi.fn(),
  routerReplace: vi.fn(),
  dialogConfirm: vi.fn(),
  toastSuccess: vi.fn(),
  toastError: vi.fn(),
  toastInfo: vi.fn(),
  settings: null,
}))

vi.mock('vue-router', () => ({
  useRoute: () => harness.route,
  useRouter: () => ({
    push: harness.routerPush,
    replace: harness.routerReplace,
  }),
}))

vi.mock('../../src/api/client.js', () => ({ api: harness.api }))

vi.mock('../../src/composables/useAuth.js', () => ({
  useAuth: () => ({ isAuthed: harness.isAuthed, user: harness.user }),
}))

vi.mock('../../src/composables/useDialog.js', () => ({
  useDialog: () => ({
    confirm: harness.dialogConfirm,
    alert: vi.fn(),
    prompt: vi.fn(),
  }),
  useToast: () => ({
    success: harness.toastSuccess,
    error: harness.toastError,
    info: harness.toastInfo,
  }),
}))

vi.mock('../../src/composables/useSettings.js', () => ({
  useSettings: () => ({ settings: harness.settings }),
}))

import Rooms from '../../src/views/Rooms.vue'
import JoinRoomLanding from '../../src/views/JoinRoomLanding.vue'
import JoinRoomDialog from '../../src/components/JoinRoomDialog.vue'
import CreateRoomDialog from '../../src/components/CreateRoomDialog.vue'
import EditRoomDialog from '../../src/components/EditRoomDialog.vue'
import ShareCardDialog from '../../src/components/ShareCardDialog.vue'

function apiErr(status, code, message, data = {}) {
  const err = new Error(message)
  err.status = status
  err.code = code
  err.data = { error: message, code, ...data }
  return err
}

function deferred() {
  let resolve
  let reject
  const promise = new Promise((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

const wrappers = []
function track(w) {
  wrappers.push(w)
  return w
}

beforeEach(() => {
  vi.clearAllMocks()
  harness.isAuthed = ref(false)
  harness.user = ref(null)
  harness.route = reactive({ params: { code: 'TEST01' }, query: {}, fullPath: '/join/TEST01' })
  harness.settings = ref({ siteTitle: '像素游戏厅' })
  if (typeof sessionStorage !== 'undefined') sessionStorage.clear()
  harness.api.roomsPublic.mockResolvedValue({ rooms: [], total: 0, page: 1, limit: 60, hasMore: false })
  harness.api.roomsMine.mockResolvedValue({ rooms: [], total: 0, page: 1, limit: 60, hasMore: false })
  harness.api.romsPublic.mockResolvedValue({ roms: [] })
  harness.api.romsMine.mockResolvedValue({ roms: [] })
})

afterEach(() => {
  while (wrappers.length) wrappers.pop().unmount()
})

describe('JoinRoomLanding distinct error states, ticket handoff, and race guard', () => {
  test('stores ticket in sessionStorage without putting it in URL query', async () => {
    harness.route.params.code = 'ab12cd'
    harness.api.roomJoin.mockResolvedValueOnce({
      room: { id: 1, code: 'AB12CD', romId: 9 },
      ticket: 'signed-ticket-123',
    })

    track(mount(JoinRoomLanding, { global: { stubs: { 'router-link': true } } }))
    await flushPromises()

    expect(harness.api.roomJoin).toHaveBeenCalledTimes(1)
    expect(sessionStorage.getItem('room:AB12CD:ticket')).toBe('signed-ticket-123')
    expect(harness.routerReplace).toHaveBeenCalledWith({
      path: '/play/9',
      query: { room: 'AB12CD' },
    })
  })

  test('distinguishes closed (410), not_found (404), rate_limited (429), network_error, and guest_play_disabled', async () => {
    harness.route.params.code = 'END123'
    harness.api.roomJoin.mockRejectedValueOnce(apiErr(410, 'room_closed', '房间已关闭'))
    let w = track(mount(JoinRoomLanding, { global: { stubs: { 'router-link': true } } }))
    await flushPromises()
    expect(w.find('[data-testid="join-landing-closed"]').exists()).toBe(true)
    expect(w.text()).toContain('这个房间已经结束啦')

    harness.api.roomJoin.mockRejectedValueOnce(apiErr(429, 'rate_limited', '请求过于频繁'))
    w = track(mount(JoinRoomLanding, { global: { stubs: { 'router-link': true } } }))
    await flushPromises()
    expect(w.find('[data-testid="join-landing-error"]').exists()).toBe(true)
    expect(w.text()).toContain('操作过于频繁')
    expect(w.find('[data-testid="join-landing-retry"]').exists()).toBe(true)

    harness.api.roomJoin.mockRejectedValueOnce(apiErr(0, 'network_error', '网络连接失败'))
    w = track(mount(JoinRoomLanding, { global: { stubs: { 'router-link': true } } }))
    await flushPromises()
    expect(w.text()).toContain('网络连接失败')

    harness.api.roomJoin.mockRejectedValueOnce(apiErr(401, 'guest_play_disabled', '请先登录'))
    w = track(mount(JoinRoomLanding, { global: { stubs: { 'router-link': true } } }))
    await flushPromises()
    expect(w.find('[data-testid="join-landing-guest-disabled"]').exists()).toBe(true)
    expect(w.find('[data-testid="join-landing-login"]').exists()).toBe(true)
  })

  test('ignores stale roomJoin response when room code changes quickly', async () => {
    const first = deferred()
    const second = deferred()
    harness.route.params.code = 'ROOM01'
    harness.api.roomJoin
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise)

    track(mount(JoinRoomLanding, { global: { stubs: { 'router-link': true } } }))
    await nextTick()

    harness.route.params.code = 'ROOM02'
    await nextTick()

    second.resolve({ room: { code: 'ROOM02', romId: 22 }, ticket: 't2' })
    await flushPromises()
    first.resolve({ room: { code: 'ROOM01', romId: 11 }, ticket: 't1' })
    await flushPromises()

    expect(harness.routerReplace).toHaveBeenCalledTimes(1)
    expect(harness.routerReplace).toHaveBeenCalledWith({
      path: '/play/22',
      query: { room: 'ROOM02' },
    })
    expect(sessionStorage.getItem('room:ROOM02:ticket')).toBe('t2')
    expect(sessionStorage.getItem('room:ROOM01:ticket')).toBeNull()
  })
})

describe('JoinRoomDialog.vue', () => {
  test('shows wrong password message instead of "此房间需要密码", persists ticket, and emits once without router.push', async () => {
    harness.api.roomJoin
      .mockRejectedValueOnce(apiErr(401, 'bad_room_password', '密码不正确', { needsPassword: true }))
      .mockResolvedValueOnce({
        room: { id: 5, code: 'LOCK01', romId: 8, name: '密码房' },
        ticket: 'tkt-lock-01',
      })

    const w = track(mount(JoinRoomDialog, {
      props: { room: { code: 'LOCK01', name: '密码房', hostUsername: 'alice', hasPassword: true, romTitle: '魂斗罗' } },
      global: { stubs: { teleport: true, 'router-link': true } },
    }))

    await w.get('#join-dialog-password').setValue('wrongpw')
    await w.get('form').trigger('submit')
    await flushPromises()
    expect(w.get('[role="alert"]').text()).toBe('密码不正确')

    await w.get('#join-dialog-password').setValue('rightpw')
    await w.get('form').trigger('submit')
    await flushPromises()

    expect(sessionStorage.getItem('room:LOCK01:ticket')).toBe('tkt-lock-01')
    expect(sessionStorage.getItem('room:LOCK01:pw')).toBe('rightpw')
    expect(w.emitted('joined')).toHaveLength(1)
    expect(harness.routerPush).not.toHaveBeenCalled()
  })

  test('strips spaces from pasted room code and supports Escape close via useFocusTrap', async () => {
    harness.api.roomJoin.mockResolvedValueOnce({
      room: { code: 'ABC123', romId: 4 },
      ticket: 'tkt-abc',
    })
    const w = track(mount(JoinRoomDialog, {
      attachTo: document.body,
      global: { stubs: { teleport: true, 'router-link': true } },
    }))
    const input = w.get('#join-dialog-code')
    expect(input.attributes('maxlength')).toBe('12')
    await input.setValue(' ab-c 123 ')
    await w.get('form').trigger('submit')
    await flushPromises()
    expect(harness.api.roomJoin).toHaveBeenCalledWith('ABC123', '')

    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
    expect(w.emitted('close')).toHaveLength(1)
  })
})

describe('CreateRoomDialog & EditRoomDialog private game guard', () => {
  test('CreateRoomDialog hides public room option for private game and forces isPublic: false', async () => {
    harness.api.romsMine.mockResolvedValueOnce({
      roms: [{ id: 7, title: '我的私密游戏', platform: 'nes', isPublic: false }],
    })
    harness.api.roomCreate.mockResolvedValueOnce({
      id: 9,
      code: 'PRIV01',
      name: '我的私密游戏 一起玩',
      romId: 7,
      isPublic: false,
      allowPlay: true,
    })

    const w = track(mount(CreateRoomDialog, {
      global: { stubs: { teleport: true } },
    }))
    await flushPromises()

    await w.get('.rom-row').trigger('click')
    await nextTick()

    expect(w.find('[data-testid="create-room-public-opt"]').exists()).toBe(false)
    expect(w.find('[data-testid="private-rom-room-notice"]').exists()).toBe(true)

    await w.get('form').trigger('submit')
    await flushPromises()

    expect(harness.api.roomCreate).toHaveBeenCalledWith(expect.objectContaining({
      romId: 7,
      isPublic: false,
    }))
  })

  test('EditRoomDialog hides public toggle for private game and handles private_rom_public_room error', async () => {
    harness.api.roomUpdate.mockRejectedValueOnce(
      apiErr(400, 'private_rom_public_room', '私密游戏不能设为公开房间'),
    )
    const w = track(mount(EditRoomDialog, {
      props: {
        room: {
          id: 1,
          code: 'EDIT01',
          name: '测试房间',
          romId: 3,
          romTitle: '测试游戏',
          isPublic: false,
          allowPlay: true,
          hasPassword: false,
        },
      },
      global: { stubs: { teleport: true } },
    }))

    await w.get('#edit-room-public').setValue(true)
    await w.get('form').trigger('submit')
    await flushPromises()

    expect(w.find('[data-testid="edit-private-rom-room-notice"]').exists()).toBe(true)
    expect(w.find('[data-testid="edit-room-public-opt"]').exists()).toBe(false)
    expect(w.get('[role="alert"]').text()).toContain('私密游戏不能设为公开房间')
  })
})

describe('ShareCardDialog clipboard fallback', () => {
  test('never claims copied when clipboard API and execCommand both fail, and shows manual copy textarea', async () => {
    Object.defineProperty(navigator, 'clipboard', { value: undefined, configurable: true })
    const origExec = document.execCommand
    document.execCommand = vi.fn(() => false)

    try {
      const w = track(mount(ShareCardDialog, {
        props: {
          open: true,
          mode: 'room',
          roomCode: 'NOCLP1',
          roomName: 'admin 的 魂斗罗',
          hostUsername: 'admin',
          romId: 2,
          gameTitle: '魂斗罗',
          platform: 'nes',
        },
        global: { stubs: { teleport: true } },
      }))

      // Deduplicates auto-generated roomName
      expect(w.find('.room-label').exists()).toBe(false)

      await w.get('[data-testid="copy-share-slogan"]').trigger('click')
      await flushPromises()

      expect(w.get('[data-testid="share-feedback"]').text()).not.toContain('已复制')
      const ta = w.get('[data-testid="manual-copy-box"] textarea')
      expect(ta.element.value).toContain('NOCLP1')
    } finally {
      document.execCommand = origExec
    }
  })
})

describe('Rooms.vue states, tickets, cover URLs, and honest action labels', () => {
  test('renders guest_play_disabled prompt, load error with retry, and uses useDialog on close', async () => {
    harness.api.roomsPublic.mockRejectedValueOnce(apiErr(401, 'guest_play_disabled', '请先登录'))
    const w = track(mount(Rooms, {
      global: { stubs: { 'router-link': true, CreateRoomDialog: true, JoinRoomDialog: true, EditRoomDialog: true, teleport: true } },
    }))
    await flushPromises()
    expect(w.find('[data-testid="rooms-guest-disabled"]').exists()).toBe(true)
    expect(w.find('[data-testid="rooms-quick-match-btn"]').exists()).toBe(false)
    expect(w.find('[data-testid="rooms-quick-match-login"]').exists()).toBe(true)

    // When quick-match itself returns guest_play_disabled (e.g. setting flipped live), only show inline notice (no duplicate toast)
    harness.settings.value = { siteTitle: '像素游戏厅', guestPlayEnabled: true }
    harness.api.roomsPublic.mockResolvedValueOnce({ rooms: [], total: 0, page: 1, limit: 60, hasMore: false })
    const wLive = track(mount(Rooms, {
      global: { stubs: { 'router-link': true, CreateRoomDialog: true, JoinRoomDialog: true, EditRoomDialog: true, teleport: true } },
    }))
    await flushPromises()
    harness.api.roomQuickMatch.mockRejectedValueOnce(apiErr(401, 'guest_play_disabled', '请先登录'))
    await wLive.get('[data-testid="rooms-quick-match-btn"]').trigger('click')
    await flushPromises()
    expect(wLive.get('[data-testid="rooms-quick-match-notice"]').text()).toContain('请先登录后再快速加入房间')
    expect(harness.toastInfo).not.toHaveBeenCalled()

    harness.api.roomsPublic.mockRejectedValueOnce(apiErr(500, 'internal', '服务器错误'))
    const w2 = track(mount(Rooms, {
      global: { stubs: { 'router-link': true, CreateRoomDialog: true, JoinRoomDialog: true, EditRoomDialog: true, teleport: true } },
    }))
    await flushPromises()
    expect(w2.find('[data-testid="rooms-load-error"]').exists()).toBe(true)

    harness.api.roomsPublic.mockResolvedValueOnce({ rooms: [], total: 0, page: 1, limit: 60, hasMore: false })
    await w2.get('[data-testid="rooms-retry-btn"]').trigger('click')
    await flushPromises()
    expect(w2.text()).toContain('还没有公开房间')
  })

  test('hides vacant-2P badge on offline host, matches button text to role, avoids bare thumbnail URL, and closes via dialog', async () => {
    harness.isAuthed.value = true
    harness.user.value = { id: 1, username: 'host1' }
    harness.api.roomsMine.mockResolvedValue({
      rooms: [{
        id: 1, code: 'MYRM01', name: '我的房', isPublic: true, allowPlay: true,
        hostOnline: true, hasVacantP2: true, romId: 10, romTitle: '魂斗罗', romPlatform: 'nes',
        hostUsername: 'host1',
      }],
    })
    harness.api.roomsPublic.mockResolvedValue({
      rooms: [
        {
          id: 2, code: 'OFF001', name: '离线房', isPublic: true, allowPlay: true,
          hostOnline: false, hasVacantP2: true, romId: 11, romTitle: 'Offline Game', romPlatform: 'nes',
          hostUsername: 'bob',
        },
        {
          id: 3, code: 'LOC001', name: '双语房', isPublic: true, allowPlay: true,
          hostOnline: true, hasVacantP2: true, romId: 12, romTitle: 'Metal Slug X',
          romLocalizedTitle: { zh: '合金弹头 X', en: 'Metal Slug X' },
          romPlatform: 'arcade', hostUsername: 'carol',
        },
      ],
      total: 2, page: 1, limit: 60, hasMore: false,
    })

    const w = track(mount(Rooms, {
      global: { stubs: { 'router-link': true, CreateRoomDialog: true, JoinRoomDialog: true, EditRoomDialog: true, teleport: true } },
    }))
    await flushPromises()

    // Offline host room must NOT display vacant-2P badge and shows 进入等待
    const pubRows = w.findAll('section:nth-of-type(2) .list .row')
    expect(pubRows[0].find('[data-testid="vacant-p2-badge"]').exists()).toBe(false)
    expect(pubRows[0].text()).toContain('进入等待')

    // Live vacant-2P room shows backend localizedTitle and 加入当 2P
    expect(pubRows[1].get('.room-game-title').text()).toBe('合金弹头 X')
    expect(pubRows[1].get('.room-game-title-en').text()).toBe('Metal Slug X')
    expect(pubRows[1].text()).toContain('加入当 2P')

    // Clicking share without versioned thumbnailUrl does NOT request bare /api/roms/:id/thumbnail
    await pubRows[1].get('[data-testid="room-row-share-btn"]').trigger('click')
    await nextTick()
    expect(w.find('[data-testid="share-card-dialog"] img').exists()).toBe(false)

    // Quick-match stores ticket + reserveToken and navigates directly to /play/:romId?room=:code
    harness.api.roomQuickMatch.mockResolvedValueOnce({
      room: { id: 3, code: 'LOC001', romId: 12 },
      ticket: 'tkt-qm-1',
      reserveToken: 'res-qm-1',
    })
    await w.get('[data-testid="rooms-quick-match-btn"]').trigger('click')
    await flushPromises()
    expect(sessionStorage.getItem('room:LOC001:ticket')).toBe('tkt-qm-1')
    expect(sessionStorage.getItem('room:LOC001:reserve')).toBe('res-qm-1')
    expect(harness.routerPush).toHaveBeenCalledWith('/play/12?room=LOC001')

    // Closing own room uses useDialog().confirm instead of window.confirm
    harness.dialogConfirm.mockResolvedValueOnce(true)
    harness.api.roomClose.mockResolvedValueOnce({ ok: true })
    await w.get('section:nth-of-type(1) .btn-danger').trigger('click')
    await flushPromises()
    expect(harness.dialogConfirm).toHaveBeenCalledTimes(1)
    expect(harness.api.roomClose).toHaveBeenCalledWith('MYRM01')
    expect(harness.toastSuccess).toHaveBeenCalledWith('房间已关闭')
  })
})
