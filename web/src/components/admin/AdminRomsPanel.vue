<template>
  <section class="panel-card panel" role="tabpanel" id="panel-roms" aria-labelledby="tab-roms">
    <div class="panel-head">
      <div class="head-left">
        <h2 class="panel-title">游戏管理</h2>
        <div class="sub-seg" role="tablist" aria-label="游戏视图切换">
          <button
            type="button"
            role="tab"
            :aria-selected="subTab === 'active'"
            class="sub-seg-btn"
            :class="{ active: subTab === 'active' }"
            data-testid="admin-roms-tab-active"
            @click="switchSubTab('active')"
          >
            在架游戏
          </button>
          <button
            type="button"
            role="tab"
            :aria-selected="subTab === 'trash'"
            class="sub-seg-btn"
            :class="{ active: subTab === 'trash' }"
            data-testid="admin-roms-tab-trash"
            @click="switchSubTab('trash')"
          >
            全站回收站
          </button>
          <button
            type="button"
            role="tab"
            :aria-selected="subTab === 'removed'"
            class="sub-seg-btn"
            :class="{ active: subTab === 'removed' }"
            data-testid="admin-roms-tab-removed"
            @click="switchSubTab('removed')"
          >
            已下架
          </button>
        </div>
      </div>

      <button
        v-if="subTab === 'active'"
        type="button"
        class="btn btn-primary btn-sm touch-btn"
        data-testid="admin-roms-upload-btn"
        @click="$emit('open-upload')"
      >
        上传游戏
      </button>
    </div>

    <p v-if="subTab === 'trash'" class="trash-note" role="status">
      显示全站玩家自行移至回收站的游戏（仍占用上传者存储空间）。管理员可协助恢复或彻底删除。
    </p>
    <p v-else-if="subTab === 'removed'" class="trash-note" role="status">
      显示已被管理员下架的游戏，原上传者无法自行恢复；管理员可恢复上架或彻底删除。
    </p>

    <div class="filter-bar">
      <div class="search-wrap">
        <label for="admin-roms-search" class="sr-only">搜索游戏名称</label>
        <input
          id="admin-roms-search"
          v-model="query"
          type="search"
          class="input filter-input"
          placeholder="搜索游戏名、拼音或文件名…"
          data-testid="admin-roms-search"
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

      <label for="admin-roms-platform" class="sr-only">按平台筛选</label>
      <select
        id="admin-roms-platform"
        v-model="platformFilter"
        class="input filter-select"
        data-testid="admin-roms-platform"
        @change="onFilterChange"
      >
        <option value="">全部平台</option>
        <option v-for="p in platformOptions" :key="p.id" :value="p.id">{{ p.label }}</option>
      </select>
    </div>

    <div v-if="loading && roms.length === 0" class="state-box" role="status">
      <div v-for="i in 3" :key="i" class="skeleton skel-row"></div>
      <p class="state-text">正在加载游戏列表…</p>
    </div>

    <div v-else-if="loadError" class="error-box" role="alert" data-testid="admin-roms-error">
      <p class="error-msg">游戏列表加载失败：{{ loadError }}</p>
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
          @click="loadRoms"
        >
          重试
        </button>
      </div>
    </div>

    <div v-else-if="roms.length === 0" class="empty-state">
      <h3>{{ emptyTitle }}</h3>
      <p v-if="query || platformFilter">可以尝试清空搜索词或切换平台筛选。</p>
      <p v-else-if="subTab === 'trash'">全站当前没有玩家自行移至回收站的游戏。</p>
      <p v-else-if="subTab === 'removed'">当前没有被管理员下架的游戏。</p>
      <p v-else>站点还没有上传任何在架游戏。</p>
    </div>

    <template v-else>
      <div class="tbl" :aria-busy="loading ? 'true' : 'false'">
        <div class="trow trow-head trow-roms">
          <div>游戏</div>
          <div>平台</div>
          <div>上传者</div>
          <div>{{ timeColumnLabel }}</div>
          <div>状态</div>
          <div class="right">操作</div>
        </div>

        <div
          v-for="r in roms"
          :key="r.id"
          class="trow trow-roms"
          :data-testid="`admin-rom-row-${r.id}`"
        >
          <div class="u-name">
            <span class="pdot" :style="{ background: platColor(r.platform) }" aria-hidden="true"></span>
            <div class="rom-meta">
              <div class="rt">{{ r.title }}</div>
              <div v-if="r.localizedTitle?.zh && r.localizedTitle.zh !== r.title" class="rt-zh">
                {{ r.localizedTitle.zh }}
              </div>
              <div class="rf">
                {{ r.fileName || '—' }} · {{ fmtSize(r.fileSize) }} · {{ buildStatusLabel(r) }}
              </div>
            </div>
          </div>

          <div class="plat-col">
            <span class="plat-badge">
              <span class="plat-dot" :style="{ background: platColor(r.platform) }" aria-hidden="true"></span>
              {{ platLabel(r.platform) }}
            </span>
          </div>

          <div class="meta-col">
            <span class="cell-label">上传者</span>
            <span>@{{ r.owner?.username || '—' }}</span>
          </div>

          <div class="meta-col">
            <span class="cell-label">{{ timeColumnLabel }}</span>
            <span>{{ fmtTime(displayTime(r), { showYear: true }) }}</span>
          </div>

          <div class="status-col">
            <template v-if="subTab === 'active'">
              <button
                type="button"
                class="pill-tag pill-toggle"
                :class="[
                  r.isPublic ? 'pill-pub' : 'pill-priv',
                  { 'is-busy': togglingId === r.id, 'is-blocked': togglingId !== r.id && !canAdminPublishRom(r) && !r.isPublic },
                ]"
                :disabled="togglingId === r.id || (!canAdminPublishRom(r) && !r.isPublic)"
                :title="publishToggleTitle(r)"
                @click="togglePublic(r)"
              >
                {{ togglingId === r.id ? '处理中…' : (r.isPublic ? '公开' : '私密') }}
              </button>
            </template>
            <template v-else>
              <span v-if="r.removedByAdminAt" class="pill-tag pill-takedown">已被管理员下架</span>
              <span v-else class="pill-tag pill-priv">回收站</span>
            </template>
          </div>

          <div class="actions">
            <template v-if="subTab === 'active'">
              <button type="button" class="btn btn-sm action-btn" @click="play(r)">试玩</button>
              <button
                type="button"
                class="btn btn-sm action-btn"
                data-testid="admin-rom-takedown"
                :disabled="busyId === r.id"
                @click="softDeleteOrTakedown(r)"
              >
                {{ isOwnRom(r) ? '移至回收站' : '下架' }}
              </button>
              <button
                type="button"
                class="btn btn-sm btn-danger action-btn"
                data-testid="admin-rom-purge"
                :disabled="busyId === r.id"
                @click="permanentDelete(r)"
              >
                彻底删除
              </button>
            </template>
            <template v-else>
              <button
                type="button"
                class="btn btn-sm btn-restore action-btn"
                data-testid="admin-rom-restore"
                :disabled="busyId === r.id"
                @click="restoreRom(r)"
              >
                恢复
              </button>
              <button
                type="button"
                class="btn btn-sm btn-danger action-btn"
                data-testid="admin-rom-purge"
                :disabled="busyId === r.id"
                @click="permanentDelete(r)"
              >
                彻底删除
              </button>
            </template>
          </div>
        </div>
      </div>

      <AdminPagination
        :total="total"
        :page="page"
        :limit="limit"
        :has-more="hasMore"
        :loading="loading"
        label="游戏列表分页"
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
import { fmtSize, fmtTime } from '../../utils/format.js'
import { classifyAdminError, formatAdminError } from './adminErrors.js'
import AdminPagination from './AdminPagination.vue'

const props = defineProps({
  currentUserId: { type: Number, default: null },
  currentUsername: { type: String, default: '' },
})

const emit = defineEmits(['open-upload', 'mutated', 'load-error', 'load-ok'])

const router = useRouter()
const dialog = useDialog()
const toast = useToast()

const subTab = ref('active')
const query = ref('')
const platformFilter = ref('')
const page = ref(1)
const limit = 20
const total = ref(0)
const hasMore = ref(false)
const roms = ref([])
const loading = ref(false)
const loadError = ref('')
const loadErrorKind = ref('other')

const togglingId = ref(null)
const busyId = ref(null)

let searchTimer = null
let listAbort = null
let listEpoch = 0

const platformOptions = computed(() => (
  Object.entries(platforms).map(([id, p]) => ({ id, label: p.shortLabel || id.toUpperCase() }))
))

const emptyTitle = computed(() => {
  if (query.value || platformFilter.value) return '没有找到匹配的游戏'
  if (subTab.value === 'trash') return '全站回收站为空'
  if (subTab.value === 'removed') return '暂无已下架游戏'
  return '没有找到匹配的游戏'
})

const timeColumnLabel = computed(() => {
  if (subTab.value === 'removed') return '下架时间'
  if (subTab.value === 'trash') return '删除时间'
  return '上传时间'
})

function displayTime(r) {
  if (subTab.value === 'removed') return r.removedByAdminAt || r.updatedAt || r.createdAt
  return r.updatedAt || r.createdAt
}

function isOwnRom(r) {
  return props.currentUserId != null && (r.userId === props.currentUserId || r.owner?.id === props.currentUserId)
}

function canAdminPublishRom(rom) {
  return rom.compatStatus === 'ready' || rom.publicationMode === 'manual'
}

function publishToggleTitle(rom) {
  if (togglingId.value === rom.id) return '正在切换状态…'
  if (rom.isPublic) return '点击设为私密'
  if (!canAdminPublishRom(rom)) return '该游戏尚未通过兼容性测试，暂时不能公开'
  return '点击设为公开'
}

function buildStatusLabel(rom) {
  if (rom.compatStatus === 'ready') return '已验证'
  if (rom.publicationMode === 'manual') return '手动上传'
  if (rom.compatStatus === 'unverified') return '待验证'
  if (rom.compatStatus === 'broken') return '不兼容'
  return rom.compatStatus ? '其他状态' : '无可用版本'
}

async function loadRoms() {
  listAbort?.abort()
  const controller = new AbortController()
  listAbort = controller
  const epoch = ++listEpoch
  loading.value = true
  loadError.value = ''
  loadErrorKind.value = 'other'
  try {
    const params = {
      q: query.value.trim(),
      platform: platformFilter.value,
      status: subTab.value,
      page: page.value,
      limit,
    }
    const res = await api.adminRoms(params, { signal: controller.signal })
    if (epoch !== listEpoch) return
    roms.value = Array.isArray(res?.roms) ? res.roms : []
    total.value = typeof res?.total === 'number' ? res.total : roms.value.length
    hasMore.value = Boolean(res?.hasMore)
    if (typeof res?.page === 'number' && res.page >= 1) page.value = res.page
    emit('load-ok', 'roms')
  } catch (err) {
    if (epoch !== listEpoch || err?.aborted) return
    const kind = classifyAdminError(err)
    const msg = formatAdminError(err, '无法加载游戏列表，请重试')
    loadErrorKind.value = kind
    loadError.value = msg
    emit('load-error', { source: 'roms', kind, message: msg })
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

function switchSubTab(next) {
  if (subTab.value === next) return
  subTab.value = next
  page.value = 1
  loadRoms()
}

function scheduleSearch() {
  if (searchTimer !== null) clearTimeout(searchTimer)
  searchTimer = setTimeout(() => {
    page.value = 1
    loadRoms()
  }, 300)
}

function searchNow() {
  if (searchTimer !== null) clearTimeout(searchTimer)
  page.value = 1
  loadRoms()
}

function clearSearch() {
  query.value = ''
  searchNow()
}

function onFilterChange() {
  page.value = 1
  loadRoms()
}

function goPage(nextPage) {
  if (nextPage < 1 || nextPage === page.value) return
  page.value = nextPage
  loadRoms()
}

async function togglePublic(r) {
  if (!r.isPublic && !canAdminPublishRom(r)) {
    toast.info('该游戏尚未通过兼容性测试，暂时不能公开')
    return
  }
  togglingId.value = r.id
  try {
    const updated = await api.romUpdate(r.id, { isPublic: !r.isPublic })
    const idx = roms.value.findIndex((x) => x.id === r.id)
    if (idx !== -1) roms.value[idx] = { ...roms.value[idx], ...updated }
    toast.success(updated?.isPublic ? `已公开《${r.title}》` : `已将《${r.title}》设为私密`)
    emit('mutated', { kind: 'rom-visibility' })
  } catch (err) {
    toast.error(formatAdminError(err, '切换公开状态失败'))
  } finally {
    togglingId.value = null
  }
}

async function softDeleteOrTakedown(r) {
  const own = isOwnRom(r)
  const confirmed = await dialog.confirm({
    title: own ? `移至回收站：${r.title}` : `下架游戏：${r.title}`,
    message: own
      ? `将《${r.title}》移至回收站后，关联房间会被关闭，你可随时在「全站回收站」恢复。`
      : `下架《${r.title}》后，该游戏会取消公开、立即关闭关联房间，且原上传者无法自行恢复。`,
    confirmText: own ? '移至回收站' : '确认下架',
    danger: true,
  })
  if (!confirmed) return

  busyId.value = r.id
  try {
    await api.romDelete(r.id)
    roms.value = roms.value.filter((x) => x.id !== r.id)
    total.value = Math.max(0, total.value - 1)
    toast.success(own ? `已将《${r.title}》移至回收站` : `已下架《${r.title}》`)
    emit('mutated', { kind: 'rom-takedown' })
    if (roms.value.length === 0 && page.value > 1) {
      page.value -= 1
      loadRoms()
    }
  } catch (err) {
    toast.error(formatAdminError(err, own ? '移至回收站失败' : '下架失败'))
  } finally {
    busyId.value = null
  }
}

async function permanentDelete(r) {
  const confirmed = await dialog.confirm({
    title: `彻底删除：${r.title}`,
    message: `彻底删除后无法恢复！系统将一并删除《${r.title}》关联的所有房间和玩家云端存档（底层文件由垃圾回收自动清理）。`,
    confirmText: '彻底删除',
    danger: true,
  })
  if (!confirmed) return

  busyId.value = r.id
  try {
    await api.romDelete(r.id, { permanent: true })
    roms.value = roms.value.filter((x) => x.id !== r.id)
    total.value = Math.max(0, total.value - 1)
    toast.success(`已彻底删除《${r.title}》`)
    emit('mutated', { kind: 'rom-purge' })
    if (roms.value.length === 0 && page.value > 1) {
      page.value -= 1
      loadRoms()
    }
  } catch (err) {
    toast.error(formatAdminError(err, '彻底删除失败'))
  } finally {
    busyId.value = null
  }
}

async function restoreRom(r) {
  busyId.value = r.id
  try {
    await api.romRestore(r.id)
    roms.value = roms.value.filter((x) => x.id !== r.id)
    total.value = Math.max(0, total.value - 1)
    toast.success(`已恢复《${r.title}》`)
    emit('mutated', { kind: 'rom-restore' })
    if (roms.value.length === 0 && page.value > 1) {
      page.value -= 1
      loadRoms()
    }
  } catch (err) {
    toast.error(formatAdminError(err, '恢复失败'))
  } finally {
    busyId.value = null
  }
}

function handleUploaded(r) {
  if (!r || subTab.value !== 'active') return
  const item = r.owner?.username
    ? r
    : { ...r, owner: props.currentUserId != null ? { id: props.currentUserId, username: props.currentUsername || 'admin' } : r.owner }
  const idx = roms.value.findIndex((x) => x.id === item.id)
  if (idx !== -1) {
    roms.value.splice(idx, 1, item)
  } else if (page.value === 1 && !query.value.trim() && (!platformFilter.value || platformFilter.value === item.platform)) {
    roms.value = [item, ...roms.value]
    total.value += 1
  }
}

function play(r) { router.push(`/play/${r.id}`) }
function platColor(p) { return getPlatform(p).color }
function platLabel(p) { return getPlatform(p).shortLabel }

defineExpose({ reload: loadRoms, handleUploaded })

onMounted(loadRoms)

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
  margin-bottom: 14px;
  flex-wrap: wrap;
}
.head-left {
  display: flex;
  align-items: center;
  gap: 14px;
  flex-wrap: wrap;
}
.panel-title { font-size: 16px; font-weight: 600; margin: 0; }

.sub-seg {
  display: inline-flex;
  padding: 2px;
  border-radius: var(--r-sm);
  background: var(--bg-2);
  border: 1px solid var(--border);
}
.sub-seg-btn {
  border: 0;
  background: transparent;
  color: var(--text-secondary);
  font-size: 13px;
  font-weight: 500;
  padding: 5px 12px;
  border-radius: 5px;
  cursor: pointer;
}
.sub-seg-btn.active {
  background: var(--bg-1);
  color: var(--text-primary);
  font-weight: 600;
  box-shadow: var(--shadow-xs);
}

.trash-note {
  margin: 0 0 14px;
  padding: 10px 12px;
  border-radius: var(--r-sm);
  background: var(--bg-2);
  border: 1px solid var(--border);
  font-size: 13px;
  color: var(--text-secondary);
  line-height: 1.5;
}

.filter-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 16px;
  flex-wrap: wrap;
}
.search-wrap { display: flex; align-items: center; gap: 6px; flex: 1; min-width: 180px; max-width: 340px; }
.filter-input { flex: 1; min-width: 0; }
.filter-select { width: 140px; }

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
  grid-template-columns: minmax(180px, 1.9fr) 92px minmax(90px, 0.8fr) 144px 104px minmax(210px, auto);
  gap: 12px;
  align-items: center;
  padding: 12px 14px;
  border-radius: var(--r-md);
  border: 1px solid transparent;
  transition: background var(--t-fast);
}
.trow:not(.trow-head):hover { background: var(--bg-2); }
.trow-head {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-secondary);
  padding: 10px 14px;
  border-bottom: 1px solid var(--border);
  border-radius: 0;
}
.right { text-align: right; }

.u-name { display: flex; align-items: center; gap: 10px; min-width: 0; }
.pdot { width: 10px; height: 10px; border-radius: 50%; flex-shrink: 0; }
.rom-meta { min-width: 0; flex: 1; }
.rt {
  font-size: 14px;
  font-weight: 600;
  color: var(--text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.rt-zh {
  font-size: 12px;
  color: var(--text-secondary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.rf {
  font-size: 12px;
  color: var(--text-secondary);
  margin-top: 2px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.plat-badge {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 3px 10px;
  border-radius: var(--r-pill);
  font-size: 12px;
  font-weight: 600;
  background: var(--bg-2);
  border: 1px solid var(--border);
  color: var(--text-primary);
  white-space: nowrap;
}
.plat-dot { width: 7px; height: 7px; border-radius: 50%; flex-shrink: 0; }

.meta-col { font-size: 13px; color: var(--text-secondary); min-width: 0; overflow-wrap: anywhere; }
.cell-label { display: none; font-size: 12px; color: var(--text-secondary); margin-right: 6px; }

.pill-tag {
  display: inline-flex;
  align-items: center;
  padding: 4px 10px;
  border-radius: var(--r-pill);
  font-size: 12px;
  font-weight: 600;
  border: 1px solid transparent;
  white-space: nowrap;
}
.pill-pub { background: color-mix(in srgb, var(--success) 14%, transparent); color: var(--success-text); }
.pill-priv { background: var(--bg-3); color: var(--text-secondary); }
.pill-takedown { background: color-mix(in srgb, var(--error) 14%, transparent); color: var(--error-text); }

.pill-toggle {
  cursor: pointer;
  font-family: inherit;
  min-height: 28px;
}
.pill-toggle:hover:not(:disabled) { border-color: var(--border-strong); }
.pill-toggle.is-busy:disabled { opacity: 0.7; cursor: wait; }
.pill-toggle.is-blocked:disabled { opacity: 0.65; cursor: not-allowed; }

.actions { display: flex; gap: 6px; justify-content: flex-end; flex-wrap: wrap; }
.btn-restore {
  color: var(--success-text);
  border-color: color-mix(in srgb, var(--success) 45%, var(--border-strong));
}
.btn-restore:hover:not(:disabled) {
  background: color-mix(in srgb, var(--success) 10%, transparent);
}

@media (max-width: 1080px) {
  .trow-head { display: none; }
  .trow-roms {
    grid-template-columns: minmax(0, 1fr) auto;
    gap: 10px 12px;
    padding: 14px;
    background: var(--bg-1);
    border-color: var(--border);
  }
  .trow-roms:not(.trow-head):hover { background: var(--bg-1); }
  .plat-col { justify-self: end; }
  .meta-col { grid-column: 1 / -1; }
  .status-col { grid-column: 1 / -1; }
  .cell-label { display: inline; }
  .actions {
    grid-column: 1 / -1;
    justify-content: flex-start;
    padding-top: 6px;
    border-top: 1px dashed var(--border);
  }
}
@media (max-width: 600px) {
  .panel { padding: 14px; }
  .search-wrap { max-width: none; width: 100%; }
  .filter-select { width: 100%; }
  .rt, .rt-zh, .rf { white-space: normal; overflow-wrap: anywhere; }
}
@media (max-width: 768px), (pointer: coarse) {
  .sub-seg-btn, .touch-btn, .action-btn, .clear-btn, .pill-toggle { min-height: 44px; padding: 0 14px; }
  .filter-input, .filter-select { min-height: 44px; }
}
</style>
