import { createRouter, createWebHistory } from 'vue-router'
import { useAuth } from '../composables/useAuth.js'
import { useToast } from '../composables/useDialog.js'
import { safeGetItem, safeSetItem } from '../utils/safeStorage.js'

const CHUNK_RELOAD_KEY = 'pa:chunk-reload-ts'
const CHUNK_RELOAD_COOLDOWN_MS = 15_000

/**
 * 校验并归一化登录后回跳地址，仅允许站内相对路径，防止开放重定向和循环跳转 /auth。
 */
export function sanitizeRedirect(raw) {
  if (typeof raw !== 'string') return ''
  const trimmed = raw.trim()
  if (!trimmed.startsWith('/') || trimmed.startsWith('//')) return ''
  if (trimmed.startsWith('/auth')) return ''
  return trimmed
}

export function isChunkLoadError(err) {
  const msg = String(err?.message || err || '')
  return (
    /Failed to fetch dynamically imported module/i.test(msg) ||
    /Importing a module script failed/i.test(msg) ||
    /Loading chunk [\w-]+ failed/i.test(msg) ||
    /Expected a JavaScript(-or-Wasm)? module script/i.test(msg) ||
    /Unable to preload CSS/i.test(msg)
  )
}

/**
 * 站点发版后分片加载失败时自动刷新一次，并用 sessionStorage 防无限循环。
 */
export function attemptChunkReload(targetUrl) {
  if (typeof window === 'undefined') return false
  const now = Date.now()
  const lastRaw = safeGetItem('session', CHUNK_RELOAD_KEY, '0')
  const last = Number(lastRaw) || 0
  if (now - last < CHUNK_RELOAD_COOLDOWN_MS) {
    try {
      useToast().error('站点已更新，请手动刷新页面')
    } catch {}
    return false
  }
  const stored = safeSetItem('session', CHUNK_RELOAD_KEY, String(now))
  if (!stored) {
    // 无法写入 sessionStorage 时不自动刷新，避免陷入死循环
    try {
      useToast().error('站点已更新，请手动刷新页面')
    } catch {}
    return false
  }
  if (targetUrl && targetUrl !== window.location.pathname + window.location.search + window.location.hash) {
    window.location.assign(targetUrl)
  } else {
    window.location.reload()
  }
  return true
}

const routes = [
  {
    path: '/',
    name: 'Gallery',
    component: () => import('../views/Gallery.vue'),
  },
  {
    path: '/auth',
    name: 'Auth',
    component: () => import('../views/Auth.vue'),
    meta: { guestOnly: true },
  },
  {
    path: '/my',
    name: 'MyRoms',
    component: () => import('../views/MyRoms.vue'),
    meta: { requiresAuth: true },
  },
  {
    path: '/rooms',
    name: 'Rooms',
    component: () => import('../views/Rooms.vue'),
  },
  {
    path: '/admin',
    name: 'Admin',
    component: () => import('../views/Admin.vue'),
    meta: { requiresAdmin: true },
  },
  {
    path: '/play/:id',
    name: 'Player',
    component: () => import('../views/Player.vue'),
    props: true,
    meta: { fullscreen: true },
  },
  {
    path: '/join/:code',
    name: 'JoinRoom',
    component: () => import('../views/JoinRoomLanding.vue'),
    props: true,
  },
  { path: '/:pathMatch(.*)*', redirect: '/' },
]

const router = createRouter({
  history: createWebHistory(),
  routes,
  scrollBehavior() { return { top: 0 } },
})

router.beforeEach(async (to) => {
  if (to.meta.requiresAuth || to.meta.requiresAdmin || to.meta.guestOnly) {
    const auth = useAuth()
    if (!auth.ready.value) {
      await auth.refresh()
    }
    const currentUser = auth.user.value
    if (to.meta.requiresAuth && !currentUser) {
      return { path: '/auth', query: { redirect: to.fullPath } }
    }
    if (to.meta.requiresAdmin) {
      if (!currentUser) {
        return { path: '/auth', query: { redirect: to.fullPath } }
      }
      if (currentUser.role !== 'admin') {
        return { path: '/' }
      }
    }
    if (to.meta.guestOnly && currentUser) {
      return sanitizeRedirect(to.query?.redirect) || '/'
    }
  }
  return true
})

router.onError((err, to) => {
  if (isChunkLoadError(err)) {
    attemptChunkReload(to?.fullPath)
  }
})

export default router
