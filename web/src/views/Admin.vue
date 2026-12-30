<template>
  <main class="admin container">
    <header class="page-head">
      <div>
        <h1 class="page-title">管理后台</h1>
        <p class="page-sub">管理用户、游戏、联机房间以及站点设置</p>
      </div>
    </header>

    <AdminStats
      :stats="stats"
      :loading="statsLoading"
      :error="statsError"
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
      @saved-quota="onSavedQuota"
      @dirty-change="siteDirty = $event"
    />

    <AdminUsersPanel
      v-if="tab === 'users'"
      :current-user-id="me?.id ?? null"
      :saved-default-quota-bytes="savedDefaultQuotaBytes"
      :active-admin-count="stats?.adminCount ?? null"
      @mutated="onPanelMutated"
    />

    <AdminRomsPanel
      v-if="tab === 'roms'"
      ref="romsPanelRef"
      :current-user-id="me?.id ?? null"
      :current-username="me?.username || ''"
      @open-upload="showUpload = true"
      @mutated="onPanelMutated"
    />

    <AdminRoomsPanel
      v-if="tab === 'rooms'"
      @mutated="onPanelMutated"
    />

    <UploadDialog v-if="showUpload" @close="showUpload = false" @uploaded="onUploaded" />
  </main>
</template>

<script setup>
import { onBeforeUnmount, onMounted, ref } from 'vue'
import { api } from '../api/client.js'
import { useAuth } from '../composables/useAuth.js'
import UploadDialog from '../components/UploadDialog.vue'
import AdminStats from '../components/admin/AdminStats.vue'
import AdminSitePanel from '../components/admin/AdminSitePanel.vue'
import AdminUsersPanel from '../components/admin/AdminUsersPanel.vue'
import AdminRomsPanel from '../components/admin/AdminRomsPanel.vue'
import AdminRoomsPanel from '../components/admin/AdminRoomsPanel.vue'
import { formatAdminError } from '../components/admin/adminErrors.js'

const auth = useAuth() || {}
const { user: me } = auth

const tab = ref('site')
const siteDirty = ref(false)
const savedDefaultQuotaBytes = ref(0)
const showUpload = ref(false)
const romsPanelRef = ref(null)

const stats = ref(null)
const statsLoading = ref(false)
const statsError = ref('')

let statsAbort = null
let statsEpoch = 0

async function loadStats() {
  statsAbort?.abort()
  const controller = new AbortController()
  statsAbort = controller
  const epoch = ++statsEpoch
  statsLoading.value = true
  statsError.value = ''
  try {
    const res = await api.adminStats({ signal: controller.signal })
    if (epoch !== statsEpoch) return
    if (res && typeof res === 'object') {
      stats.value = res
    }
  } catch (err) {
    if (epoch !== statsEpoch || err?.aborted) return
    statsError.value = formatAdminError(err, '无法加载统计数据')
  } finally {
    if (epoch === statsEpoch) statsLoading.value = false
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

onMounted(loadStats)

onBeforeUnmount(() => {
  statsAbort?.abort()
})
</script>

<style scoped>
.admin {
  padding-bottom: 60px;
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
}
</style>
