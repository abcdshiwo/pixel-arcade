import { flushPromises, mount, RouterLinkStub } from '@vue/test-utils'
import { defineComponent, nextTick, reactive, ref } from 'vue'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'

const state = vi.hoisted(() => ({
  api: {
    me: vi.fn(),
    login: vi.fn(),
    register: vi.fn(),
    logout: vi.fn(),
    changePassword: vi.fn(),
  },
  blobStats: vi.fn(),
  clearCache: vi.fn(),
  route: null,
  routerPush: vi.fn(),
  routerReplace: vi.fn(),
  settings: null,
}))

vi.mock('vue-router', () => ({
  createRouter: () => ({
    beforeEach: vi.fn(),
    onError: vi.fn(),
    push: state.routerPush,
    replace: state.routerReplace,
  }),
  createWebHistory: () => ({}),
  useRoute: () => state.route,
  useRouter: () => ({
    push: state.routerPush,
    replace: state.routerReplace,
  }),
}))

vi.mock('../../src/composables/useSettings.js', () => ({
  useSettings: () => ({
    settings: state.settings,
  }),
}))

vi.mock('../../src/composables/useBlobCache.js', () => ({
  stats: (...args) => state.blobStats(...args),
  clearCache: (...args) => state.clearCache(...args),
}))

import DialogHost from '../../src/components/DialogHost.vue'
import ToastHost from '../../src/components/ToastHost.vue'
import AppHeader from '../../src/components/AppHeader.vue'
import ChangePasswordDialog from '../../src/components/ChangePasswordDialog.vue'
import Auth from '../../src/views/Auth.vue'
import { api } from '../../src/api/client.js'
import { useAuth } from '../../src/composables/useAuth.js'
import {
  clearAllToasts,
  resetDialogsForTest,
  useDialog,
  useToast,
} from '../../src/composables/useDialog.js'
import { useFocusTrap } from '../../src/composables/useFocusTrap.js'

beforeEach(() => {
  vi.clearAllMocks()
  resetDialogsForTest()
  clearAllToasts()
  sessionStorage.clear()
  state.route = reactive({ name: 'Gallery', fullPath: '/', meta: {}, query: {} })
  state.settings = ref({
    siteTitle: '像素游戏厅',
    siteSubtitle: 'Pixel Arcade 在线怀旧游戏厅',
    registrationEnabled: true,
    netplayEnabled: true,
    guestPlayEnabled: false,
  })
  state.blobStats.mockResolvedValue({ count: 1, bytes: 24 * 1024 })
  state.clearCache.mockResolvedValue(undefined)
  globalThis.fetch = vi.fn(async (url) => {
    if (String(url) === '/api/auth/me') {
      return new Response(JSON.stringify({ user: { id: 2, username: 'player1', role: 'user' } }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }
    if (String(url) === '/api/auth/logout') {
      return new Response(JSON.stringify({ ok: true }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }
    if (String(url) === '/api/auth/login') {
      return new Response(JSON.stringify({ id: 2, username: 'player1', role: 'user' }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }
    if (String(url) === '/api/auth/register') {
      return new Response(JSON.stringify({ id: 9, username: 'new_player', role: 'user' }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }
    return new Response(JSON.stringify({ ok: true }), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    })
  })
})

afterEach(() => {
  resetDialogsForTest()
  clearAllToasts()
  document.body.innerHTML = ''
})

describe('DialogHost and ToastHost', () => {
  test('confirm, alert, and prompt resolve promises with validation and Escape cancel', async () => {
    const wrapper = mount(DialogHost, { attachTo: document.body })
    const dialog = useDialog()

    const confirmPromise = dialog.confirm({
      title: '删除游戏',
      message: '确认删除？',
      confirmText: '删掉',
      danger: true,
    })
    await nextTick()
    expect(document.body.textContent).toContain('删除游戏')
    expect(document.querySelector('[data-testid="global-dialog-confirm"]').className).toContain('btn-danger-solid')
    document.querySelector('[data-testid="global-dialog-confirm"]').click()
    expect(await confirmPromise).toBe(true)

    const escConfirm = dialog.confirm({ title: '二次确认', message: '点取消' })
    await nextTick()
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
    expect(await escConfirm).toBe(false)

    const promptPromise = dialog.prompt({
      title: '重命名',
      defaultValue: '  ',
      validate: (v) => (v.trim() ? '' : '名称不能为空'),
    })
    await nextTick()
    document.querySelector('form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
    await nextTick()
    expect(document.querySelector('[role="alert"]').textContent).toContain('名称不能为空')

    const input = document.querySelector('[data-testid="global-dialog-input"]')
    input.value = '魂斗罗'
    input.dispatchEvent(new Event('input', { bubbles: true }))
    await nextTick()
    document.querySelector('form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
    expect(await promptPromise).toBe('魂斗罗')

    wrapper.unmount()
  })

  test('confirm supports optional third button with custom values, defaultFocus on cancel, and focus wrapping', async () => {
    const wrapper = mount(DialogHost, { attachTo: document.body })
    const dialog = useDialog()

    // Existing 2-button call must not render third button
    const twoBtnPromise = dialog.confirm({ title: '两按钮', message: '旧行为' })
    await nextTick()
    expect(document.querySelector('[data-testid="global-dialog-secondary"]')).toBeNull()
    document.querySelector('[data-testid="global-dialog-cancel"]').click()
    expect(await twoBtnPromise).toBe(false)

    // 3-button call with defaultFocus: 'cancel'
    const choicePromise = dialog.confirm({
      title: '离开房间',
      message: '请选择',
      confirmText: '暂时离开',
      confirmValue: 'leave',
      secondaryText: '关闭房间',
      secondaryValue: 'close',
      secondaryDanger: true,
      cancelText: '取消',
      cancelValue: 'cancel',
      defaultFocus: 'cancel',
    })
    await nextTick()

    const closeBtn = document.querySelector('.pa-dialog-head button[aria-label="关闭"]')
    const secondaryBtn = document.querySelector('[data-testid="global-dialog-secondary"]')
    const cancelBtn = document.querySelector('[data-testid="global-dialog-cancel"]')
    const confirmBtn = document.querySelector('[data-testid="global-dialog-confirm"]')

    expect(secondaryBtn).not.toBeNull()
    expect(secondaryBtn.textContent.trim()).toBe('关闭房间')
    expect(secondaryBtn.className).toContain('btn-danger-solid')
    expect(document.activeElement).toBe(cancelBtn)

    // Shift+Tab from cancel -> secondary
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true, bubbles: true, cancelable: true }))
    expect(document.activeElement).toBe(cancelBtn) // native focus isn't moved by synthetic Tab in happy-dom unless at boundary
    // Focus last (confirm) then Tab wraps to first (close X)
    confirmBtn.focus()
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }))
    expect(document.activeElement).toBe(closeBtn)
    // Shift+Tab from first wraps to last (confirm)
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true, bubbles: true, cancelable: true }))
    expect(document.activeElement).toBe(confirmBtn)

    // Escape resolves cancelValue
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    expect(await choicePromise).toBe('cancel')

    // Secondary button resolves secondaryValue
    const closeChoice = dialog.confirm({
      title: '离开房间',
      confirmText: '暂时离开',
      confirmValue: 'leave',
      secondaryText: '关闭房间',
      secondaryValue: 'close',
      secondaryDanger: true,
      cancelText: '取消',
      cancelValue: 'cancel',
      defaultFocus: 'cancel',
    })
    await nextTick()
    document.querySelector('[data-testid="global-dialog-secondary"]').click()
    expect(await closeChoice).toBe('close')

    // Confirm button resolves confirmValue
    const leaveChoice = dialog.confirm({
      title: '离开房间',
      confirmText: '暂时离开',
      confirmValue: 'leave',
      secondaryText: '关闭房间',
      secondaryValue: 'close',
      secondaryDanger: true,
      cancelText: '取消',
      cancelValue: 'cancel',
      defaultFocus: 'cancel',
    })
    await nextTick()
    document.querySelector('[data-testid="global-dialog-confirm"]').click()
    expect(await leaveChoice).toBe('leave')

    wrapper.unmount()
  })

  test('ToastHost renders accessible roles and deduplicates repeated messages', async () => {
    const wrapper = mount(ToastHost, { attachTo: document.body })
    const toast = useToast()

    toast.success('已保存')
    toast.success('已保存')
    toast.error('失败了')
    await nextTick()

    const okEl = document.querySelector('[data-testid="toast-success"]')
    const errEl = document.querySelector('[data-testid="toast-error"]')
    expect(okEl.getAttribute('role')).toBe('status')
    expect(okEl.textContent).toContain('×2')
    expect(errEl.getAttribute('role')).toBe('alert')

    wrapper.unmount()
  })
})

describe('useFocusTrap', () => {
  test('enters container, wraps Tab navigation, calls onEscape, and restores focus', async () => {
    const opener = document.createElement('button')
    opener.textContent = 'open'
    document.body.appendChild(opener)
    opener.focus()

    const onEscape = vi.fn()
    const TrapDemo = defineComponent({
      setup() {
        const panel = ref(null)
        useFocusTrap(panel, { onEscape })
        return { panel }
      },
      template: '<div ref="panel"><button class="b1">one</button><button class="b2">two</button></div>',
    })

    const wrapper = mount(TrapDemo, { attachTo: document.body })
    await nextTick()

    const b1 = wrapper.get('.b1').element
    const b2 = wrapper.get('.b2').element
    expect(document.activeElement).toBe(b1)

    // Shift+Tab on first wraps to last
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true, bubbles: true, cancelable: true }))
    expect(document.activeElement).toBe(b2)

    // Tab on last wraps to first
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }))
    expect(document.activeElement).toBe(b1)

    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    expect(onEscape).toHaveBeenCalledTimes(1)

    wrapper.unmount()
    expect(document.activeElement).toBe(opener)
  })
})

describe('AppHeader, Auth, and ChangePasswordDialog', () => {
  test('AppHeader defers IDB cache stats until menu open, uses KB format, ARIA menu, and stays on public page on logout', async () => {
    const auth = useAuth()
    await auth.refresh()

    const dialogWrapper = mount(DialogHost, { attachTo: document.body })
    const wrapper = mount(AppHeader, {
      attachTo: document.body,
      global: {
        components: { RouterLink: RouterLinkStub },
        stubs: { ChangePasswordDialog: true },
      },
    })
    await flushPromises()

    expect(state.blobStats).not.toHaveBeenCalled()
    expect(wrapper.get('.nav').text()).toContain('联机')
    expect(wrapper.get('.nav').text()).not.toContain('对战')
    expect(wrapper.get('.theme-btn').attributes('aria-label')).toBeTruthy()

    const trigger = wrapper.get('.user-chip')
    expect(trigger.attributes('aria-haspopup')).toBe('menu')
    await trigger.trigger('click')
    await flushPromises()

    expect(state.blobStats).toHaveBeenCalledTimes(1)
    expect(wrapper.get('.menu').attributes('role')).toBe('menu')
    expect(wrapper.text()).toContain('24 KB')
    expect(wrapper.text()).toContain('玩家')

    // Logout on public page should not push to /auth
    const items = wrapper.findAll('[role="menuitem"]')
    await items[2].trigger('click')
    await flushPromises()
    expect(state.routerPush).not.toHaveBeenCalledWith('/auth')

    wrapper.unmount()
    dialogWrapper.unmount()
  })

  test('Auth validates Chinese username and 8-char password rules, sets autocomplete, and shows redirect hint', async () => {
    state.route.query = { mode: 'register', redirect: '/play/42' }
    const wrapper = mount(Auth)
    await flushPromises()

    expect(wrapper.get('[data-testid="auth-redirect-hint"]').text()).toContain('自动进入游戏')
    expect(wrapper.get('label[for="auth-username"]').text()).toBe('用户名')
    expect(wrapper.get('#auth-password').attributes('autocomplete')).toBe('new-password')

    await wrapper.get('#auth-username').setValue('中文昵称')
    await wrapper.get('#auth-password').setValue('valid1234')
    await wrapper.get('form').trigger('submit.prevent')
    expect(wrapper.get('[data-testid="auth-error"]').text()).toContain('暂不支持中文')

    await wrapper.get('#auth-username').setValue('new_player')
    await wrapper.get('#auth-password').setValue('123456')
    await wrapper.get('form').trigger('submit.prevent')
    expect(wrapper.get('[data-testid="auth-error"]').text()).toContain('至少 8 位')

    await wrapper.get('#auth-password').setValue('        ')
    await wrapper.get('form').trigger('submit.prevent')
    expect(wrapper.get('[data-testid="auth-error"]').text()).toContain('不能全是空格')

    await wrapper.get('#auth-password').setValue('strongpass1')
    await wrapper.get('form').trigger('submit.prevent')
    await flushPromises()
    expect(state.routerReplace).toHaveBeenCalledWith('/play/42')

    wrapper.unmount()
  })

  test('ChangePasswordDialog enforces 8-char non-blank non-identical password and Escape close', async () => {
    const spy = vi.spyOn(api, 'changePassword').mockResolvedValue({ ok: true })
    const wrapper = mount(ChangePasswordDialog, { attachTo: document.body })
    await nextTick()

    const cur = document.querySelector('#cp-current')
    const next = document.querySelector('#cp-new')
    const conf = document.querySelector('#cp-confirm')
    const setVal = (el, v) => {
      el.value = v
      el.dispatchEvent(new Event('input', { bubbles: true }))
    }

    setVal(cur, 'oldpass123')
    setVal(next, 'oldpass123')
    setVal(conf, 'oldpass123')
    await nextTick()
    document.querySelector('.dialog form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
    await nextTick()
    expect(document.querySelector('.dialog [role="alert"]').textContent).toContain('不能与当前密码相同')

    setVal(next, 'newpass456')
    setVal(conf, 'newpass456')
    await nextTick()
    document.querySelector('.dialog form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
    await flushPromises()
    expect(spy).toHaveBeenCalledWith('oldpass123', 'newpass456')

    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    expect(wrapper.emitted('close')).toBeTruthy()

    wrapper.unmount()
    spy.mockRestore()
  })

  test('useAuth syncs logout across tabs via storage event', async () => {
    const auth = useAuth()
    await auth.refresh()
    expect(auth.isAuthed.value).toBe(true)

    window.dispatchEvent(new StorageEvent('storage', {
      key: 'pa-auth-sync-event',
      newValue: JSON.stringify({ type: 'logout', ts: Date.now() }),
    }))
    await nextTick()
    expect(auth.isAuthed.value).toBe(false)
    expect(auth.user.value).toBe(null)
  })
})
