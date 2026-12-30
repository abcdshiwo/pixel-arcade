<template>
  <main class="admin container">
    <header class="page-head">
      <div>
        <h1 class="page-title">管理后台</h1>
        <p class="page-sub">管理用户、游戏、联机房间以及站点设置</p>
      </div>
    </header>

    <div
      v-if="bannerMeta"
      class="admin-global-banner"
      :class="`is-${bannerKind}`"
      role="alert"
      :data-testid="bannerMeta.testId"
    >
      <div class="banner-text">
        <strong>{{ bannerMeta.title }}</strong>
        <span>{{ bannerMeta.description }}</span>
      </div>
      <div class="banner-actions">
        <button
          v-if="bannerMeta.primaryLabel"
          type="button"
          class="btn btn-primary btn-sm touch-btn"
          :data-testid="bannerKind === 'unauthorized' ? 'admin-relogin-btn' : 'admin-go-home-btn'"
          @click="onBannerPrimaryAction"
        >
          {{ bannerMeta.primaryLabel }}
        </button>
        <button
          type="button"
          class="btn btn-sm touch-btn"
          :class="{ 'btn-primary': !bannerMeta.primaryLabel }"
          data-testid="admin-banner-retry-btn"
          @click="retryAll"
        >
          {{ bannerMeta.retryLabel }}
        </button>
      </div>
    </div>

    <AdminStats
      :stats="stats"
      :loading="statsLoading"
      :error="statsError"
      :hide-error="bannerKind !== 'other'"
      @retry="loadStats"
    />

    <div class="seg-wrap">
      <div class="seg admin-seg" role="tablist" aria-label="管理后台栏目">
        <button
          id="tab-site"
          type="button"
          role="tab"
          :aria-selected="tab === 'site'"
          aria-controls="panel-site"
          class="seg-btn admin-tab-btn"
          :class="{ active: tab === 'site' }"
          @click="tab = 'site'"
        >
          站点
          <span v-if="siteDirty" class="dirty-dot" title="有未保存的修改" aria-label="有未保存的修改"></span>
        </button>
        <button
          id="tab-users"
          type="button"
          role="tab"
          :aria-selected="tab === 'users'"
          aria-controls="panel-users"
          class="seg-btn admin-tab-btn"
          :class="{ active: tab === 'users' }"
          @click="tab = 'users'"
        >
          用户
        </button>
        <button
          id="tab-roms"
          type="button"
          role="tab"
          :aria-selected="tab === 'roms'"
          aria-controls="panel-roms"
          class="seg-btn admin-tab-btn"
          :class="{ active: tab === 'roms' }"
          @click="tab = 'roms'"
        >
          游戏
        </button>
        <button
          id="tab-rooms"
          type="button"
          role="tab"
          :aria-selected="tab === 'rooms'"
          aria-controls="panel-rooms"
          class="seg-btn admin-tab-btn"
          :class="{ active: tab === 'rooms' }"
          @click="tab = 'rooms'"
        >
          房间
        </button>
      </div>
    </div>

    <AdminSitePanel
      v-show="tab === 'site'"
      ref="sitePanelRef"
      @saved-quota="onSavedQuota"
      @dirty-change="siteDirty = $event"
      @load-error="onPanelLoadError"
      @load-ok="onPanelLoadOk"
    />

    <AdminUsersPanel
      v-if="tab === 'users'"
      ref="usersPanelRef"
      :current-user-id="me?.id ?? null"
      :saved-default-quota-bytes="savedDefaultQuotaBytes"
      :active-admin-count="stats?.adminCount ?? null"
      @mutated="onPanelMutated"
      @load-error="onPanelLoadError"
      @load-ok="onPanelLoadOk"
    />

    <AdminRomsPanel
      v-if="tab === 'roms'"
      ref="romsPanelRef"
      :current-user-id="me?.id ?? null"
      :current-username="me?.username || ''"
      @open-upload="showUpload = true"
      @mutated="onPanelMutated"
      @load-error="onPanelLoadError"
      @load-ok="onPanelLoadOk"
    />

    <AdminRoomsPanel
      v-if="tab === 'rooms'"
      ref="roomsPanelRef"
      @mutated="onPanelMutated"
      @load-error="onPanelLoadError"
      @load-ok="onPanelLoadOk"
    />

    <UploadDialog v-if="showUpload" @close="showUpload = false" @uploaded="onUploaded" />
  </main>
</template>

<script setup>
import { computed, onBeforeUnmount, onMounted, reactive, ref } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../api/client.js'
import { useAuth } from '../composables/useAuth.js'
import UploadDialog from '../components/UploadDialog.vue'
import AdminStats from '../components/admin/AdminStats.vue'
import AdminSitePanel from '../components/admin/AdminSitePanel.vue'
import AdminUsersPanel from '../components/admin/AdminUsersPanel.vue'
import AdminRomsPanel from '../components/admin/AdminRomsPanel.vue'
import AdminRoomsPanel from '../components/admin/AdminRoomsPanel.vue'
import { classifyAdminError, formatAdminError, getAdminErrorBannerMeta } from '../components/admin/adminErrors.js'

const router = useRouter()
const auth = useAuth() || {}
const { user: me } = auth

const tab = ref('site')
const siteDirty = ref(false)
const savedDefaultQuotaBytes = ref(0)
const showUpload = ref(false)
const sitePanelRef = ref(null)
const usersPanelRef = ref(null)
const romsPanelRef = ref(null)
const roomsPanelRef = ref(null)

const stats = ref(null)
const statsLoading = ref(false)
const statsError = ref('')
const statsErrorKind = ref('other')

const panelErrorKinds = reactive({
  site: 'other',
  users: 'other',
  roms: 'other',
  rooms: 'other',
})

const bannerKind = computed(() => {
  const activeKinds = [statsErrorKind.value, panelErrorKinds[tab.value] || 'other']
  if (activeKinds.includes('unauthorized')) return 'unauthorized'
  if (activeKinds.includes('forbidden')) return 'forbidden'
  if (activeKinds.includes('network')) return 'network'
  return 'other'
})

const bannerMeta = computed(() => getAdminErrorBannerMeta(bannerKind.value))

let statsAbort = null
let statsEpoch = 0

async function loadStats() {
  statsAbort?.abort()
  const controller = new AbortController()
  statsAbort = controller
  const epoch = ++statsEpoch
  statsLoading.value = true
  statsError.value = ''
  statsErrorKind.value = 'other'
  try {
    const res = await api.adminStats({ signal: controller.signal })
    if (epoch !== statsEpoch) return
    if (res && typeof res === 'object') {
      stats.value = res
    }
  } catch (err) {
    if (epoch !== statsEpoch || err?.aborted) return
    statsErrorKind.value = classifyAdminError(err)
    statsError.value = formatAdminError(err, '无法加载统计数据')
  } finally {
    if (epoch === statsEpoch) statsLoading.value = false
  }
}

function onPanelLoadError({ source, kind }) {
  if (source && source in panelErrorKinds) {
    panelErrorKinds[source] = kind || 'other'
  }
}

function onPanelLoadOk(source) {
  if (source && source in panelErrorKinds) {
    panelErrorKinds[source] = 'other'
  }
}

function onBannerPrimaryAction() {
  if (bannerKind.value === 'unauthorized') {
    router?.push?.({ path: '/auth', query: { redirect: '/admin' } })
  } else if (bannerKind.value === 'forbidden') {
    router?.push?.('/')
  }
}

function retryAll() {
  loadStats()
  if (tab.value === 'site') sitePanelRef.value?.reload?.()
  else if (tab.value === 'users') usersPanelRef.value?.reload?.()
  else if (tab.value === 'roms') romsPanelRef.value?.reload?.()
  else if (tab.value === 'rooms') roomsPanelRef.value?.reload?.()
}

function onNetworkOnline() {
  if (bannerKind.value === 'network') {
    retryAll()
  }
}

function onSavedQuota(bytes) {
  savedDefaultQuotaBytes.value = Number.isFinite(Number(bytes)) && Number(bytes) >= 0
    ? Math.round(Number(bytes))
    : 0
}

function onPanelMutated() {
  loadStats()
}

function onUploaded(r, meta = {}) {
  romsPanelRef.value?.handleUploaded?.(r)
  loadStats()
  if (!meta?.keepOpen) {
    showUpload.value = false
  }
}

onMounted(() => {
  loadStats()
  window.addEventListener('online', onNetworkOnline)
})

onBeforeUnmount(() => {
  statsAbort?.abort()
  window.removeEventListener('online', onNetworkOnline)
})
</script>

<style scoped>
.admin {
  padding-bottom: 60px;
}

.admin-global-banner {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  padding: 14px 16px;
  margin-bottom: 16px;
  border-radius: var(--r-md);
  border: 1px solid color-mix(in srgb, var(--error) 35%, var(--border));
  background: color-mix(in srgb, var(--error) 10%, var(--bg-1));
  color: var(--error-text);
  flex-wrap: wrap;
}
.admin-global-banner.is-network {
  border-color: color-mix(in srgb, var(--warn) 40%, var(--border));
  background: color-mix(in srgb, var(--warn) 10%, var(--bg-1));
  color: var(--warn-text);
}
.banner-text {
  display: flex;
  flex-direction: column;
  gap: 2px;
  font-size: 13px;
  line-height: 1.45;
  min-width: 0;
  flex: 1;
}
.banner-text strong {
  font-size: 14px;
  font-weight: 600;
}
.banner-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.seg-wrap {
  margin-bottom: 18px;
  overflow-x: auto;
  -webkit-overflow-scrolling: touch;
}
.admin-seg {
  display: inline-flex;
  max-width: 100%;
}
.admin-tab-btn {
  gap: 6px;
  white-space: nowrap;
  flex-shrink: 0;
}
.dirty-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--warn-text);
  display: inline-block;
}

@media (max-width: 768px), (pointer: coarse) {
  .admin-seg {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    width: 100%;
  }
  .admin-tab-btn {
    min-height: 44px;
    padding: 0 8px;
    font-size: 14px;
  }
  .touch-btn {
    min-height: 44px;
    padding: 0 14px;
  }
}
</style>
