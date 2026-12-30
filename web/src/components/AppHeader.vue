<template>
  <header class="app-header">
    <div class="inner">
      <router-link class="brand" to="/" :aria-label="`${settings?.siteTitle || '像素游戏厅'} 首页`">
        <span class="orb-brand" aria-hidden="true">{{ (settings?.siteTitle || '像').slice(0, 1) }}</span>
        <span class="brand-text">{{ settings?.siteTitle || '像素游戏厅' }}</span>
      </router-link>

      <nav class="nav" aria-label="主导航">
        <router-link to="/" class="nav-item" exact-active-class="active">游戏库</router-link>
        <router-link v-if="showNetplay" to="/rooms" class="nav-item" active-class="active">联机</router-link>
        <router-link v-if="isAuthed" to="/my" class="nav-item" active-class="active">我的</router-link>
        <router-link v-if="isAdmin" to="/admin" class="nav-item" active-class="active">管理</router-link>
      </nav>

      <div class="header-right">
        <span
          v-if="connectedPads.length > 0"
          class="gp-pill"
          data-testid="header-gamepad-badge"
          :title="`已连接 ${connectedPads.length} 只手柄（支持方向键/摇杆导航，A 确认，B 返回）`"
          :aria-label="`已连接 ${connectedPads.length} 只手柄`"
        >
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><line x1="6" y1="12" x2="10" y2="12"/><line x1="8" y1="10" x2="8" y2="14"/><line x1="15" y1="13" x2="15.01" y2="13"/><line x1="18" y1="11" x2="18.01" y2="11"/><rect x="2" y="6" width="20" height="12" rx="4"/></svg>
          <span>{{ connectedPads.length }}</span>
        </span>
        <button
          class="theme-btn"
          type="button"
          :title="themeTitle"
          :aria-label="themeTitle"
          @click="cycle"
        >
          <svg v-if="theme === 'light'" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M4.93 19.07l1.41-1.41M17.66 6.34l1.41-1.41"/></svg>
          <svg v-else width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z"/></svg>
        </button>
        <template v-if="loading">
          <div class="skeleton header-skel" aria-hidden="true"></div>
        </template>
        <template v-else-if="isAuthed">
          <div class="user-menu">
            <button
              ref="userChipRef"
              class="user-chip"
              type="button"
              aria-haspopup="menu"
              :aria-expanded="menuOpen"
              :aria-label="`账号菜单：${user?.username || ''}`"
              @click.stop="onMenuToggle"
              @keydown="onTriggerKeyDown"
            >
              <span class="avatar" aria-hidden="true">{{ initial }}</span>
              <span class="user-name">{{ user?.username }}</span>
              <svg class="user-caret" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polyline points="6 9 12 15 18 9"/></svg>
            </button>
            <Transition name="menu">
              <div
                v-if="menuOpen"
                ref="menuRef"
                class="menu"
                role="menu"
                aria-label="用户菜单"
                @click.stop
                @keydown="onMenuKeyDown"
              >
                <div class="menu-head" role="presentation">
                  <div class="menu-head-name">{{ user?.username }}</div>
                  <div class="menu-head-role">{{ user?.role === 'admin' ? '管理员' : '玩家' }}</div>
                </div>
                <div class="menu-sep" role="separator"></div>
                <button type="button" class="menu-item" role="menuitem" @click="openPassword">修改密码</button>
                <button type="button" class="menu-item" role="menuitem" @click="onClearCache">
                  清空本地缓存<span v-if="cacheLabel" class="menu-item-meta">{{ cacheLabel }}</span>
                </button>
                <button type="button" class="menu-item" role="menuitem" @click="onLogout">退出登录</button>
              </div>
            </Transition>
          </div>
        </template>
        <template v-else>
          <router-link to="/auth" class="btn btn-primary btn-sm login-link">登录</router-link>
        </template>
      </div>
    </div>
    <ChangePasswordDialog v-if="showPassword" @close="onPasswordClosed" />
  </header>
</template>

<script setup>
import { ref, computed, nextTick, onBeforeUnmount, onMounted, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useAuth } from '../composables/useAuth.js'
import { useDialog, useToast } from '../composables/useDialog.js'
import { useSettings } from '../composables/useSettings.js'
import { useTheme } from '../composables/useTheme.js'
import { useConnectedGamepads } from '../composables/useGamepads.js'
import { stats as cacheStatsFn, clearCache } from '../composables/useBlobCache.js'
import { fmtSize } from '../utils/format.js'
import ChangePasswordDialog from './ChangePasswordDialog.vue'

const { user, isAuthed, isAdmin, loading, logout } = useAuth()
const { settings } = useSettings()
const { theme, cycle } = useTheme()
const { connectedPads } = useConnectedGamepads()
const dialog = useDialog()
const toast = useToast()
const route = useRoute()
const router = useRouter()

const userChipRef = ref(null)
const menuRef = ref(null)
const cacheLabel = ref('')
const menuOpen = ref(false)
const showPassword = ref(false)

async function refreshCacheStats() {
  try {
    const res = await cacheStatsFn()
    const count = res?.count || 0
    const bytes = res?.bytes || 0
    cacheLabel.value = count > 0 ? fmtSize(bytes) : ''
  } catch {
    cacheLabel.value = ''
  }
}

async function onClearCache() {
  menuOpen.value = false
  const confirmed = await dialog.confirm({
    title: '清空本地缓存',
    message: '清空后，游戏文件和模拟器缓存会在下次打开游戏时重新下载。确定继续吗？',
    confirmText: '清空缓存',
    danger: true,
  })
  if (!confirmed) return
  try {
    await clearCache()
    cacheLabel.value = ''
    toast.success('本地缓存已清空')
  } catch {
    toast.error('当前浏览器不支持或已禁用本地缓存')
  }
}

const themeTitle = computed(() => (
  theme.value === 'light' ? '切换到深色模式' : '切换到浅色模式'
))

const showNetplay = computed(() => isAdmin.value || settings.value?.netplayEnabled !== false)
const initial = computed(() => (user.value?.username || '?').slice(0, 1).toUpperCase())

function getMenuItems() {
  if (!menuRef.value) return []
  return Array.from(menuRef.value.querySelectorAll('[role="menuitem"]:not([disabled])'))
}

function closeMenu({ restoreFocus = false } = {}) {
  if (!menuOpen.value) return
  menuOpen.value = false
  if (restoreFocus) {
    nextTick(() => userChipRef.value?.focus?.())
  }
}

function openMenu({ focusIndex = null } = {}) {
  menuOpen.value = true
  refreshCacheStats()
  if (focusIndex !== null) {
    nextTick(() => {
      const items = getMenuItems()
      if (items.length === 0) return
      const target = focusIndex < 0 ? items[items.length - 1] : items[Math.min(focusIndex, items.length - 1)]
      target?.focus?.()
    })
  }
}

function onMenuToggle(e) {
  e?.stopPropagation()
  if (menuOpen.value) closeMenu()
  else openMenu({ focusIndex: e?.detail === 0 ? 0 : null })
}

function onTriggerKeyDown(e) {
  if (e.key === 'ArrowDown') {
    e.preventDefault()
    openMenu({ focusIndex: 0 })
  } else if (e.key === 'ArrowUp') {
    e.preventDefault()
    openMenu({ focusIndex: -1 })
  }
}

function onMenuKeyDown(e) {
  const items = getMenuItems()
  const idx = items.indexOf(document.activeElement)
  if (e.key === 'Escape') {
    e.preventDefault()
    e.stopPropagation()
    closeMenu({ restoreFocus: true })
  } else if (e.key === 'ArrowDown') {
    e.preventDefault()
    if (items.length > 0) items[(idx + 1) % items.length]?.focus?.()
  } else if (e.key === 'ArrowUp') {
    e.preventDefault()
    if (items.length > 0) items[(idx - 1 + items.length) % items.length]?.focus?.()
  } else if (e.key === 'Home') {
    e.preventDefault()
    items[0]?.focus?.()
  } else if (e.key === 'End') {
    e.preventDefault()
    items[items.length - 1]?.focus?.()
  } else if (e.key === 'Tab') {
    closeMenu()
  }
}

function openPassword() {
  menuOpen.value = false
  showPassword.value = true
}

function onPasswordClosed() {
  showPassword.value = false
  nextTick(() => userChipRef.value?.focus?.())
}

async function onLogout() {
  await logout()
  menuOpen.value = false
  if (route?.meta?.requiresAuth || route?.meta?.requiresAdmin) {
    router.push('/auth')
  }
}

function onDocumentClick() {
  closeMenu()
}

watch(
  () => route?.fullPath,
  () => closeMenu(),
)

onMounted(() => {
  document.addEventListener('click', onDocumentClick)
})
onBeforeUnmount(() => {
  document.removeEventListener('click', onDocumentClick)
})
</script>

<style scoped>
.app-header {
  position: sticky;
  top: 0;
  z-index: 50;
  background: var(--glass-bg);
  backdrop-filter: var(--glass-blur);
  -webkit-backdrop-filter: var(--glass-blur);
  border-bottom: 1px solid var(--border);
}
.inner {
  max-width: 1280px;
  margin: 0 auto;
  padding: 0 24px;
  height: var(--header-h);
  display: flex;
  align-items: center;
  gap: 24px;
}

.brand {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  text-decoration: none;
  color: var(--text-primary);
  flex-shrink: 0;
}
.brand-text {
  font-size: 14px;
  font-weight: 600;
  white-space: nowrap;
}

.nav {
  display: flex;
  gap: 4px;
  flex: 1;
  min-width: 0;
  height: 100%;
  align-items: stretch;
  overflow-x: auto;
  scrollbar-width: none;
}
.nav::-webkit-scrollbar { display: none; }
.nav-item {
  display: inline-flex;
  align-items: center;
  padding: 0 12px;
  color: var(--text-primary);
  font-size: 14px;
  font-weight: 400;
  white-space: nowrap;
  flex-shrink: 0;
  border-bottom: 2px solid transparent;
  margin-bottom: -1px;
  transition: color var(--t-fast) var(--ease-out), border-color var(--t-fast) var(--ease-out);
}
.nav-item:hover { color: var(--text-primary); text-decoration: none; border-bottom-color: var(--border-strong); }
.nav-item.active {
  color: var(--text-primary);
  font-weight: 600;
  border-bottom-color: var(--accent);
}

.header-right {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}
.header-skel { width: 64px; height: 28px; }

.theme-btn {
  width: 32px; height: 32px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: 1px solid var(--border-strong);
  border-radius: var(--r-sm);
  background: var(--bg-1);
  color: var(--text-secondary);
  cursor: pointer;
  flex-shrink: 0;
  transition: background var(--t-fast) var(--ease-out), color var(--t-fast) var(--ease-out);
}
.theme-btn:hover { background: var(--bg-3); color: var(--text-primary); }

.gp-pill {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 28px;
  padding: 0 8px;
  border-radius: var(--r-pill);
  background: var(--accent-soft);
  color: var(--accent);
  font-size: 12px;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
  flex-shrink: 0;
}

.user-menu { position: relative; flex-shrink: 0; }
.user-chip {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 30px;
  padding: 0 8px 0 3px;
  border-radius: var(--r-md);
  border: 1px solid var(--border-strong);
  background: var(--bg-2);
  color: var(--text-primary);
  font-family: inherit;
  font-size: 13px;
  cursor: pointer;
  transition: border-color var(--t-fast) var(--ease-out);
}
.user-chip:hover { border-color: var(--text-tertiary); }
.user-chip svg { color: var(--text-tertiary); }

.avatar {
  width: 22px; height: 22px;
  border-radius: 4px;
  background: var(--accent-btn, var(--accent));
  color: var(--avatar-text, #FFFFFF);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 11px;
  font-weight: 700;
  flex-shrink: 0;
}
.user-name {
  max-width: 120px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.menu {
  position: absolute;
  right: 0;
  top: calc(100% + 6px);
  min-width: 220px;
  background: var(--bg-1);
  border: 1px solid var(--border-strong);
  border-radius: var(--r-md);
  padding: 6px;
  box-shadow: var(--shadow-md);
  z-index: 60;
}
.menu-head { padding: 8px 10px 10px; }
.menu-head-name { font-size: 14px; font-weight: 600; color: var(--text-primary); }
.menu-head-role { font-size: 12px; color: var(--text-tertiary); margin-top: 2px; }
.menu-sep { height: 1px; background: var(--border); margin: 4px -6px; }

.menu-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  width: 100%;
  min-height: 34px;
  padding: 6px 10px;
  text-align: left;
  border: 0;
  background: transparent;
  color: var(--text-primary);
  font-size: 13px;
  font-family: inherit;
  cursor: pointer;
  border-radius: 4px;
  transition: background var(--t-fast) var(--ease-out);
}
.menu-item:hover,
.menu-item:focus-visible { background: var(--bg-2); outline: none; }
.menu-item-meta {
  color: var(--text-tertiary);
  font-size: 11px;
  font-variant-numeric: tabular-nums;
}

.login-link { flex-shrink: 0; }

.menu-enter-active { transition: opacity 0.12s var(--ease-out), transform 0.12s var(--ease-out); }
.menu-leave-active { transition: opacity 0.1s var(--ease-out); }
.menu-enter-from, .menu-leave-to { opacity: 0; transform: translateY(-4px); }

@media (max-width: 640px) {
  .inner { padding: 0 12px; gap: 10px; }
  .brand-text { display: none; }
  .nav-item { padding: 0 8px; font-size: 13px; }
  .user-name { display: none; }
}

@media (max-width: 400px) {
  .inner { padding: 0 8px; gap: 6px; }
  .nav { gap: 2px; }
  .nav-item { padding: 0 6px; font-size: 12px; }
  .header-right { gap: 5px; }
  .theme-btn { width: 28px; height: 28px; }
  .gp-pill { display: none; }
  .user-chip { height: 28px; padding: 0 2px; gap: 0; border-radius: var(--r-sm); }
  .user-caret { display: none; }
  .login-link { padding: 0 8px; font-size: 12px; }
}
</style>
