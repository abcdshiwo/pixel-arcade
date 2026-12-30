<template>
  <section class="panel-card panel" role="tabpanel" id="panel-rooms" aria-labelledby="tab-rooms">
    <div class="panel-head">
      <h2 class="panel-title">房间管理</h2>
      <div class="filter-bar">
        <div class="search-wrap">
          <label for="admin-rooms-search" class="sr-only">搜索房间</label>
          <input
            id="admin-rooms-search"
            v-model="query"
            type="search"
            class="input filter-input"
            placeholder="搜索房间码、房名、房主、游戏名或拼音…"
            data-testid="admin-rooms-search"
            @input="scheduleSearch"
            @keydown.enter.prevent="searchNow"
          />
          <button
            v-if="query"
            type="button"
            class="btn btn-ghost btn-sm clear-btn"
            aria-label="清空搜索"
            @click="clearSearch"
          >
            清空
          </button>
        </div>

        <label for="admin-rooms-platform" class="sr-only">按平台筛选</label>
        <select
          id="admin-rooms-platform"
          v-model="platformFilter"
          class="input filter-select"
          data-testid="admin-rooms-platform"
          @change="onFilterChange"
        >
          <option value="">全部平台</option>
          <option v-for="p in platformOptions" :key="p.id" :value="p.id">{{ p.label }}</option>
        </select>

        <label for="admin-rooms-status" class="sr-only">按房间状态筛选</label>
        <select
          id="admin-rooms-status"
          v-model="statusFilter"
          class="input filter-select"
          data-testid="admin-rooms-status"
          @change="onFilterChange"
        >
          <option value="open">进行中</option>
          <option value="closed">已关闭</option>
          <option value="all">全部状态</option>
        </select>
      </div>
    </div>

    <div v-if="loading && rooms.length === 0" class="state-box" role="status">
      <div v-for="i in 3" :key="i" class="skeleton skel-row"></div>
      <p class="state-text">正在加载房间列表…</p>
    </div>

    <div v-else-if="loadError" class="error-box" role="alert" data-testid="admin-rooms-error">
      <p class="error-msg">房间列表加载失败：{{ loadError }}</p>
      <div class="error-actions">
        <button
          v-if="loadErrorKind === 'unauthorized'"
          type="button"
          class="btn btn-primary touch-btn"
          @click="goLogin"
        >
          重新登录
        </button>
        <button
          v-else-if="loadErrorKind === 'forbidden'"
          type="button"
          class="btn btn-primary touch-btn"
          @click="goHome"
        >
          返回游戏库
        </button>
        <button
          type="button"
          class="btn touch-btn"
          :class="{ 'btn-primary': loadErrorKind !== 'unauthorized' && loadErrorKind !== 'forbidden' }"
          @click="loadRooms"
        >
          重试
        </button>
      </div>
    </div>

    <div v-else-if="rooms.length === 0" class="empty-state">
      <h3>没有找到匹配的房间</h3>
      <p v-if="query || platformFilter || statusFilter !== 'open'">可以尝试清空搜索词或切换状态筛选。</p>
      <p v-else>当前没有正在进行的联机房间。</p>
    </div>

    <template v-else>
      <div class="tbl" :aria-busy="loading ? 'true' : 'false'">
        <div class="trow trow-head trow-rooms">
          <div>房间 / 游戏</div>
          <div>房主</div>
          <div>在线人数</div>
          <div>属性 / 状态</div>
          <div>时间</div>
          <div class="right">操作</div>
        </div>

        <div
          v-for="r in rooms"
          :key="r.code"
          class="trow trow-rooms"
          :class="{ 'is-closed': !isRoomOpen(r) }"
          :data-testid="`admin-room-row-${r.code}`"
        >
          <div class="room-main">
            <div class="room-title-line">
              <span class="room-code mono">{{ r.code }}</span>
              <span class="room-name">{{ r.name }}</span>
            </div>
            <div class="room-game-line">
              <span class="plat-badge">
                <span class="plat-dot" :style="{ background: platColor(r.romPlatform) }" aria-hidden="true"></span>
                {{ platLabel(r.romPlatform) }}
              </span>
              <span class="game-title">{{ r.romTitle || '未命名游戏' }}</span>
              <span v-if="r.romStatus === 0" class="mini-warn">游戏已下架</span>
              <span v-else-if="!r.romIsPublic" class="mini-muted">私密游戏</span>
            </div>
          </div>

          <div class="meta-col">
            <span class="cell-label">房主</span>
            <span class="host-line">
              <span class="online-dot" :class="r.hostOnline ? 'is-on' : 'is-off'" aria-hidden="true"></span>
              @{{ r.hostUsername || '—' }}
              <span class="host-state">（{{ r.hostOnline ? '在线' : '离线' }}）</span>
            </span>
          </div>

          <div class="meta-col">
            <span class="cell-label">人数</span>
            <span>
              {{ r.onlineCount ?? 0 }} 人 · {{ p2StatusLabel(r) }}
            </span>
          </div>

          <div class="badge-group">
            <span class="pill-tag" :class="r.isPublic ? 'pill-pub' : 'pill-priv'">
              {{ r.isPublic ? '公开' : '私密' }}
            </span>
            <span v-if="r.hasPassword" class="pill-tag pill-warn">密码房</span>
            <span class="pill-tag" :class="isRoomOpen(r) ? 'pill-active' : 'pill-closed'">
              {{ isRoomOpen(r) ? '进行中' : '已关闭' }}
            </span>
          </div>

          <div class="meta-col">
            <span class="cell-label">{{ isRoomOpen(r) ? '创建' : '关闭' }}</span>
            <span>{{ fmtTime(r.closedAt || r.createdAt, { showYear: true }) }}</span>
          </div>

          <div class="actions">
            <button
              v-if="isRoomOpen(r) && r.romStatus === 1"
              type="button"
              class="btn btn-sm action-btn"
              @click="openGame(r)"
            >
              查看游戏
            </button>
            <button
              v-if="isRoomOpen(r)"
              type="button"
              class="btn btn-sm btn-danger action-btn"
              data-testid="admin-room-close-btn"
              :disabled="busyCode === r.code"
              @click="forceCloseRoom(r)"
            >
              {{ busyCode === r.code ? '关闭中…' : '强制关闭' }}
            </button>
            <span v-else class="closed-hint">已结束</span>
          </div>
        </div>
      </div>

      <AdminPagination
        :total="total"
        :page="page"
        :limit="limit"
        :has-more="hasMore"
        :loading="loading"
        label="房间列表分页"
        @change="goPage"
      />
    </template>
  </section>
</template>

<script setup>
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../../api/client.js'
import { useDialog, useToast } from '../../composables/useDialog.js'
import { getPlatform, platforms } from '../../constants/platforms.js'
import { fmtTime } from '../../utils/format.js'
import { classifyAdminError, formatAdminError } from './adminErrors.js'
import AdminPagination from './AdminPagination.vue'

const emit = defineEmits(['mutated', 'load-error', 'load-ok'])

const router = useRouter()
const dialog = useDialog()
const toast = useToast()

const query = ref('')
const platformFilter = ref('')
const statusFilter = ref('open')
const page = ref(1)
const limit = 20
const total = ref(0)
const hasMore = ref(false)
const rooms = ref([])
const loading = ref(false)
const loadError = ref('')
const loadErrorKind = ref('other')
const busyCode = ref(null)

let searchTimer = null
let listAbort = null
let listEpoch = 0

const platformOptions = computed(() => (
  Object.entries(platforms).map(([id, p]) => ({ id, label: p.shortLabel || id.toUpperCase() }))
))

function isRoomOpen(r) {
  return Number(r?.status) === 1 && !r?.closedAt
}

function p2StatusLabel(r) {
  if (!r.allowPlay) return '仅观战'
  if (r.p2Occupied) return '2P 已就位'
  return '缺 2P'
}

async function loadRooms() {
  listAbort?.abort()
  const controller = new AbortController()
  listAbort = controller
  const epoch = ++listEpoch
  loading.value = true
  loadError.value = ''
  loadErrorKind.value = 'other'
  try {
    const res = await api.adminRooms(
      { q: query.value.trim(), platform: platformFilter.value, status: statusFilter.value, page: page.value, limit },
      { signal: controller.signal },
    )
    if (epoch !== listEpoch) return
    rooms.value = Array.isArray(res?.rooms) ? res.rooms : []
    total.value = typeof res?.total === 'number' ? res.total : rooms.value.length
    hasMore.value = Boolean(res?.hasMore)
    if (typeof res?.page === 'number' && res.page >= 1) page.value = res.page
    emit('load-ok', 'rooms')
  } catch (err) {
    if (epoch !== listEpoch || err?.aborted) return
    const kind = classifyAdminError(err)
    const msg = formatAdminError(err, '无法加载房间列表，请重试')
    loadErrorKind.value = kind
    loadError.value = msg
    emit('load-error', { source: 'rooms', kind, message: msg })
  } finally {
    if (epoch === listEpoch) loading.value = false
  }
}

function goLogin() {
  router?.push?.({ path: '/auth', query: { redirect: '/admin' } })
}

function goHome() {
  router?.push?.('/')
}

function scheduleSearch() {
  if (searchTimer !== null) clearTimeout(searchTimer)
  searchTimer = setTimeout(() => {
    page.value = 1
    loadRooms()
  }, 300)
}

function searchNow() {
  if (searchTimer !== null) clearTimeout(searchTimer)
  page.value = 1
  loadRooms()
}

function clearSearch() {
  query.value = ''
  searchNow()
}

function onFilterChange() {
  page.value = 1
  loadRooms()
}

function goPage(nextPage) {
  if (nextPage < 1 || nextPage === page.value) return
  page.value = nextPage
  loadRooms()
}

function openGame(r) {
  router.push(`/play/${r.romId}`)
}

async function forceCloseRoom(r) {
  const confirmed = await dialog.confirm({
    title: `强制关闭房间 ${r.code}`,
    message: `确定强制关闭「${r.name}」（房主 @${r.hostUsername}）吗？房间内所有玩家的联机连接将被立即断开，且操作不可撤销。`,
    confirmText: '强制关闭',
    danger: true,
  })
  if (!confirmed) return

  busyCode.value = r.code
  try {
    const res = await api.adminCloseRoom(r.code)
    toast.success(res?.alreadyClosed ? `房间 ${r.code} 此前已关闭` : `已强制关闭房间 ${r.code}`)
    emit('mutated', { kind: 'room-closed' })
    await loadRooms()
  } catch (err) {
    toast.error(formatAdminError(err, '关闭房间失败'))
  } finally {
    busyCode.value = null
  }
}

function platColor(p) { return getPlatform(p).color }
function platLabel(p) { return getPlatform(p).shortLabel }

defineExpose({ reload: loadRooms })

onMounted(loadRooms)

onBeforeUnmount(() => {
  if (searchTimer !== null) clearTimeout(searchTimer)
  listAbort?.abort()
})
</script>

<style scoped>
.panel { padding: 24px; }
.panel-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 12px;
  margin-bottom: 16px;
  flex-wrap: wrap;
}
.panel-title { font-size: 16px; font-weight: 600; margin: 0; }

.filter-bar { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
.search-wrap { display: flex; align-items: center; gap: 6px; }
.filter-input { width: 256px; }
.filter-select { width: 124px; }

.state-box { display: flex; flex-direction: column; gap: 10px; }
.skel-row { height: 56px; width: 100%; }
.state-text { margin: 4px 0 0; font-size: 13px; color: var(--text-secondary); }

.error-box {
  padding: 16px;
  border-radius: var(--r-md);
  border: 1px solid color-mix(in srgb, var(--error) 35%, var(--border));
  background: color-mix(in srgb, var(--error) 8%, var(--bg-1));
}
.error-msg { margin: 0 0 12px; font-size: 14px; font-weight: 500; color: var(--error-text); }
.error-actions { display: flex; flex-wrap: wrap; gap: 8px; }

.tbl { display: flex; flex-direction: column; gap: 4px; }
.trow {
  display: grid;
  grid-template-columns: minmax(190px, 2fr) minmax(120px, 1fr) minmax(110px, 0.9fr) minmax(140px, 1fr) 136px minmax(170px, auto);
  gap: 12px;
  align-items: center;
  padding: 12px 14px;
  border-radius: var(--r-md);
  border: 1px solid transparent;
  transition: background var(--t-fast);
}
.trow:not(.trow-head):hover { background: var(--bg-2); }
.trow.is-closed { opacity: 0.82; }
.trow-head {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-secondary);
  padding: 10px 14px;
  border-bottom: 1px solid var(--border);
  border-radius: 0;
}
.right { text-align: right; }

.room-main { display: flex; flex-direction: column; gap: 6px; min-width: 0; }
.room-title-line { display: flex; align-items: center; gap: 8px; min-width: 0; flex-wrap: wrap; }
.room-code {
  display: inline-flex;
  align-items: center;
  padding: 2px 7px;
  border-radius: var(--r-xs);
  font-size: 12px;
  font-weight: 700;
  background: var(--accent-soft);
  color: var(--accent);
}
.room-name {
  font-size: 14px;
  font-weight: 600;
  color: var(--text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.room-game-line { display: flex; align-items: center; gap: 8px; min-width: 0; flex-wrap: wrap; }
.game-title { font-size: 12px; color: var(--text-secondary); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.mini-warn { font-size: 11px; font-weight: 600; color: var(--error-text); }
.mini-muted { font-size: 11px; color: var(--text-secondary); }

.plat-badge {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 2px 8px;
  border-radius: var(--r-pill);
  font-size: 11px;
  font-weight: 600;
  background: var(--bg-2);
  border: 1px solid var(--border);
  color: var(--text-primary);
  white-space: nowrap;
}
.plat-dot { width: 6px; height: 6px; border-radius: 50%; flex-shrink: 0; }

.meta-col { font-size: 13px; color: var(--text-secondary); min-width: 0; overflow-wrap: anywhere; }
.cell-label { display: none; font-size: 12px; color: var(--text-secondary); margin-right: 6px; }
.host-line { display: inline-flex; align-items: center; gap: 5px; flex-wrap: wrap; }
.host-state { font-size: 12px; }
.online-dot { width: 7px; height: 7px; border-radius: 50%; flex-shrink: 0; }
.online-dot.is-on { background: var(--success-text); }
.online-dot.is-off { background: var(--text-secondary); opacity: 0.5; }

.badge-group { display: flex; flex-wrap: wrap; gap: 6px; }
.pill-tag {
  display: inline-flex;
  align-items: center;
  padding: 3px 9px;
  border-radius: var(--r-pill);
  font-size: 12px;
  font-weight: 600;
  white-space: nowrap;
}
.pill-pub, .pill-active { background: color-mix(in srgb, var(--success) 14%, transparent); color: var(--success-text); }
.pill-priv, .pill-closed { background: var(--bg-3); color: var(--text-secondary); }
.pill-warn { background: color-mix(in srgb, var(--warn) 14%, transparent); color: var(--warn-text); }

.actions { display: flex; gap: 6px; justify-content: flex-end; flex-wrap: wrap; align-items: center; }
.closed-hint { font-size: 12px; color: var(--text-secondary); }

@media (max-width: 1080px) {
  .trow-head { display: none; }
  .trow-rooms {
    grid-template-columns: 1fr;
    gap: 8px;
    padding: 14px;
    background: var(--bg-1);
    border-color: var(--border);
  }
  .trow-rooms:not(.trow-head):hover { background: var(--bg-1); }
  .cell-label { display: inline; }
  .actions {
    justify-content: flex-start;
    padding-top: 6px;
    border-top: 1px dashed var(--border);
  }
}
@media (max-width: 600px) {
  .panel { padding: 14px; }
  .filter-bar, .search-wrap { width: 100%; }
  .filter-input { flex: 1; width: auto; min-width: 0; }
  .filter-select { width: 100%; }
}
@media (max-width: 768px), (pointer: coarse) {
  .touch-btn, .action-btn, .clear-btn { min-height: 44px; padding: 0 14px; }
  .filter-input, .filter-select { min-height: 44px; }
}
</style>
