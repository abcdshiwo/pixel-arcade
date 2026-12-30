<template>
  <div class="app-shell" :class="{ 'app-shell--gallery': isGallery }">
    <AppHeader v-if="showChrome" />
    <router-view v-slot="{ Component, route: viewRoute }">
      <Transition name="page" mode="out-in">
        <keep-alive include="Gallery">
          <component :is="Component" :key="viewRoute.name === 'Player' ? viewRoute.path : viewRoute.fullPath" />
        </keep-alive>
      </Transition>
    </router-view>
    <footer v-if="showChrome" class="app-footer">
      <span>{{ settings?.siteTitle || '像素游戏厅' }}</span>
      <span class="dot" aria-hidden="true"> · </span>
      <span class="mono">v1.0</span>
      <span class="dot" aria-hidden="true"> · </span>
      <span>由 abcdshiwo 维护</span>
      <span class="dot" aria-hidden="true"> · </span>
      <a
        class="footer-link"
        href="https://github.com/abcdshiwo/pixel-arcade/blob/main/THIRD_PARTY_NOTICES.md"
        target="_blank"
        rel="noopener noreferrer"
      >开源许可</a>
    </footer>
    <DialogHost />
    <ToastHost />
  </div>
</template>

<script setup>
import { computed, onBeforeUnmount, onMounted } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import AppHeader from './components/AppHeader.vue'
import DialogHost from './components/DialogHost.vue'
import ToastHost from './components/ToastHost.vue'
import { useToast } from './composables/useDialog.js'
import { useSettings } from './composables/useSettings.js'
import { useGamepadUiNav } from './composables/useGamepadUiNav.js'

const route = useRoute()
const router = useRouter()
const { settings } = useSettings()
const toast = useToast()
useGamepadUiNav({ route, router })

const showChrome = computed(() => !route.meta?.fullscreen)
const isGallery = computed(() => route.name === 'Gallery')

function handleAuthExpired(event) {
  const isWrite = Boolean(event?.detail?.isWrite)
  if (isWrite) {
    toast.error('登录已过期，请重新登录', { key: 'auth-expired-write' })
  }
  if (route.meta?.requiresAuth || route.meta?.requiresAdmin) {
    const redirect = route.fullPath || '/'
    const target = { path: '/auth', query: { redirect } }
    if (typeof router.replace === 'function') router.replace(target)
    else if (typeof router.push === 'function') router.push(target)
  }
}

onMounted(() => {
  window.addEventListener('pa:auth-expired', handleAuthExpired)
})

onBeforeUnmount(() => {
  window.removeEventListener('pa:auth-expired', handleAuthExpired)
})
</script>

<style>
.app-shell {
  min-height: 100vh;
  min-height: 100dvh;
  display: flex;
  flex-direction: column;
}
.app-footer {
  margin-top: auto;
  padding: 24px 16px 28px;
  display: flex;
  flex-wrap: wrap;
  justify-content: center;
  align-items: center;
  gap: 6px 8px;
  font-size: 12px;
  color: var(--text-tertiary, #78716C);
  letter-spacing: 0.02em;
  text-align: center;
}
.app-footer .dot { color: var(--text-quaternary, #A8A29E); }
.app-footer .mono {
  font-family: ui-monospace, 'SF Mono', Menlo, Consolas, monospace;
  letter-spacing: 0.06em;
  color: var(--text-tertiary, #78716C);
}
.app-footer .footer-link {
  color: var(--text-secondary, #57534E);
  text-decoration: underline;
  text-underline-offset: 2px;
}
.app-footer .footer-link:hover {
  color: var(--accent);
}
</style>
