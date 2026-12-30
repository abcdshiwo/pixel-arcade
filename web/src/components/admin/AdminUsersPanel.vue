<template>
  <section class="panel-card panel" role="tabpanel" id="panel-users" aria-labelledby="tab-users">
    <div class="panel-head">
      <h2 class="panel-title">用户管理</h2>
      <div class="filter-bar">
        <div class="search-wrap">
          <label for="admin-users-search" class="sr-only">搜索用户名</label>
          <input
            id="admin-users-search"
            v-model="query"
            type="search"
            class="input filter-input"
            placeholder="搜索用户名…"
            data-testid="admin-users-search"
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

        <label for="admin-users-status" class="sr-only">账号状态筛选</label>
        <select
          id="admin-users-status"
          v-model="statusFilter"
          class="input filter-select"
          data-testid="admin-users-status"
          @change="onFilterChange"
        >
          <option value="all">全部状态</option>
          <option value="active">仅正常</option>
          <option value="disabled">仅已禁用</option>
        </select>
      </div>
    </div>

    <div v-if="loading && users.length === 0" class="state-box" role="status">
      <div v-for="i in 3" :key="i" class="skeleton skel-row"></div>
      <p class="state-text">正在加载用户列表…</p>
    </div>

    <div v-else-if="loadError" class="error-box" role="alert" data-testid="admin-users-error">
      <p class="error-msg">用户列表加载失败：{{ loadError }}</p>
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
          @click="loadUsers"
        >
          重试
        </button>
      </div>
    </div>

    <div v-else-if="users.length === 0" class="empty-state">
      <h3>没有找到匹配的用户</h3>
      <p v-if="query || statusFilter !== 'all'">可以尝试清空搜索词或切换状态筛选。</p>
      <p v-else>当前站点还没有用户记录。</p>
    </div>

    <template v-else>
      <div class="tbl" :aria-busy="loading ? 'true' : 'false'">
        <div class="trow trow-head trow-users">
          <div>用户名</div>
          <div>角色 / 状态</div>
          <div>已用空间 / 配额</div>
          <div>注册时间</div>
          <div class="right">操作</div>
        </div>

        <div
          v-for="u in users"
          :key="u.id"
          class="trow trow-users"
          :class="{ 'is-disabled': isUserDisabled(u) }"
          :data-testid="`admin-user-row-${u.id}`"
        >
          <div class="u-name">
            <div class="avatar" aria-hidden="true">{{ (u.username || '?').slice(0, 1).toUpperCase() }}</div>
            <div class="u-meta">
              <span class="u-username">{{ u.username }}</span>
              <span v-if="u.id === currentUserId" class="self-tag">当前账号</span>
            </div>
          </div>

          <div class="badge-group">
            <span class="pill-tag" :class="u.role === 'admin' ? 'pill-admin' : 'pill-member'">
              {{ u.role === 'admin' ? '管理员' : '玩家' }}
            </span>
            <span class="pill-tag" :class="isUserDisabled(u) ? 'pill-disabled' : 'pill-active'">
              {{ isUserDisabled(u) ? '已禁用' : '正常' }}
            </span>
          </div>

          <div class="quota-col" data-testid="admin-user-quota-cell">
            <div v-if="editingQuotaId === u.id" class="quota-edit-wrap">
              <div class="quota-edit-inline">
                <label :for="`quota-input-${u.id}`" class="sr-only">{{ u.username }} 存储配额</label>
                <input
                  :id="`quota-input-${u.id}`"
                  v-model="quotaDraftValue"
                  type="number"
                  min="0"
                  step="any"
                  inputmode="decimal"
                  class="input quota-inline-input"
                  data-testid="admin-user-quota-input"
                  placeholder="空=默认，0=不限"
                  @keydown.enter.prevent="saveUserQuota(u)"
                  @keydown.esc.prevent="cancelEditQuota"
                />
                <label :for="`quota-unit-${u.id}`" class="sr-only">配额单位</label>
                <select
                  :id="`quota-unit-${u.id}`"
                  :value="quotaDraftUnit"
                  class="input quota-unit-select"
                  data-testid="admin-user-quota-unit"
                  @change="onQuotaUnitChange($event.target.value)"
                >
                  <option v-for="unit in QUOTA_UNITS" :key="unit.id" :value="unit.id">{{ unit.label }}</option>
                </select>
              </div>
              <div class="quota-edit-actions">
                <button
                  type="button"
                  class="btn btn-sm btn-primary action-btn"
                  data-testid="admin-user-quota-save"
                  :disabled="busyId === u.id"
                  @click="saveUserQuota(u)"
                >
                  {{ busyId === u.id ? '保存中…' : '保存' }}
                </button>
                <button
                  type="button"
                  class="btn btn-sm action-btn"
                  :disabled="busyId === u.id"
                  @click="resetQuotaToDefault"
                >
                  设为默认
                </button>
                <button type="button" class="btn btn-sm btn-ghost action-btn" @click="cancelEditQuota">取消</button>
              </div>
              <p v-if="quotaError" class="field-err" role="alert">{{ quotaError }}</p>
              <p class="quota-note">留空表示跟随站点默认，填 0 表示不限空间。</p>
            </div>
            <div v-else class="quota-readout">
              <span class="cell-label">空间</span>
              <span class="mono">{{ fmtSize(u.usedBytes ?? 0) }} / {{ fmtUserQuota(u) }}</span>
            </div>
          </div>

          <div class="time-col">
            <span class="cell-label">注册</span>
            <span>{{ fmtTime(u.createdAt, { showYear: true }) }}</span>
          </div>

          <div class="actions">
            <button
              v-if="u.role !== 'admin'"
              type="button"
              class="btn btn-sm action-btn"
              data-testid="admin-user-quota-edit"
              :disabled="busyId === u.id"
              @click="startEditQuota(u)"
            >
              配额
            </button>
            <template v-if="u.id !== currentUserId">
              <button
                type="button"
                class="btn btn-sm action-btn"
                data-testid="admin-user-reset-pw"
                :disabled="busyId === u.id"
                @click="resetPassword(u)"
              >
                重置密码
              </button>
              <button
                type="button"
                class="btn btn-sm action-btn"
                data-testid="admin-user-role-toggle"
                :disabled="busyId === u.id || isProtectedLastAdmin(u)"
                :title="isProtectedLastAdmin(u) ? '不能降级最后一个启用的管理员' : ''"
                @click="toggleRole(u)"
              >
                {{ u.role === 'admin' ? '降为玩家' : '设为管理员' }}
              </button>
              <button
                type="button"
                class="btn btn-sm action-btn"
                :class="isUserDisabled(u) ? 'btn-unban' : 'btn-danger'"
                data-testid="admin-user-status-toggle"
                :disabled="busyId === u.id || (!isUserDisabled(u) && isProtectedLastAdmin(u))"
                :title="!isUserDisabled(u) && isProtectedLastAdmin(u) ? '不能禁用最后一个启用的管理员' : ''"
                @click="toggleDisabled(u)"
              >
                {{ isUserDisabled(u) ? '解禁' : '禁用' }}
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
        label="用户列表分页"
        @change="goPage"
      />
    </template>

    <OneTimePasswordDialog
      v-if="resetPwResult"
      :username="resetPwResult.username"
      :password="resetPwResult.password"
      @close="resetPwResult = null"
    />
  </section>
</template>

<script setup>
import { onBeforeUnmount, onMounted, ref } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../../api/client.js'
import { useDialog, useToast } from '../../composables/useDialog.js'
import { fmtSize, fmtTime } from '../../utils/format.js'
import { classifyAdminError, formatAdminError } from './adminErrors.js'
import { bytesToQuotaDraft, convertQuotaUnit, parseQuotaDraft, QUOTA_UNITS } from './adminQuota.js'
import AdminPagination from './AdminPagination.vue'
import OneTimePasswordDialog from './OneTimePasswordDialog.vue'

const props = defineProps({
  currentUserId: { type: Number, default: null },
  savedDefaultQuotaBytes: { type: Number, default: 0 },
  activeAdminCount: { type: Number, default: null },
})

const emit = defineEmits(['mutated', 'load-error', 'load-ok'])

const router = useRouter()
const dialog = useDialog()
const toast = useToast()

const query = ref('')
const statusFilter = ref('all')
const page = ref(1)
const limit = 20
const total = ref(0)
const hasMore = ref(false)
const users = ref([])
const loading = ref(false)
const loadError = ref('')
const loadErrorKind = ref('other')

const busyId = ref(null)
const editingQuotaId = ref(null)
const quotaDraftValue = ref('')
const quotaDraftUnit = ref('MB')
const quotaOriginalBytes = ref(null)
const quotaError = ref('')

const resetPwResult = ref(null)

let searchTimer = null
let listAbort = null
let listEpoch = 0

function isUserDisabled(u) {
  return Boolean(u?.disabled) || Number(u?.status) === 0
}

function isProtectedLastAdmin(u) {
  if (u?.role !== 'admin' || isUserDisabled(u)) return false
  return typeof props.activeAdminCount === 'number' && props.activeAdminCount <= 1
}

function fmtUserQuota(u) {
  if (u?.role === 'admin') return '不限'
  if (u?.quotaBytes === null || u?.quotaBytes === undefined) {
    return props.savedDefaultQuotaBytes > 0
      ? `默认 (${fmtSize(props.savedDefaultQuotaBytes)})`
      : '默认 (不限)'
  }
  const q = Number(u.quotaBytes)
  if (!Number.isFinite(q) || q <= 0) return '不限'
  return fmtSize(q)
}

async function loadUsers() {
  listAbort?.abort()
  const controller = new AbortController()
  listAbort = controller
  const epoch = ++listEpoch
  loading.value = true
  loadError.value = ''
  loadErrorKind.value = 'other'
  try {
    const res = await api.adminUsers(
      { q: query.value.trim(), status: statusFilter.value, page: page.value, limit },
      { signal: controller.signal },
    )
    if (epoch !== listEpoch) return
    users.value = Array.isArray(res?.users) ? res.users : []
    total.value = typeof res?.total === 'number' ? res.total : users.value.length
    hasMore.value = Boolean(res?.hasMore)
    if (typeof res?.page === 'number' && res.page >= 1) page.value = res.page
    emit('load-ok', 'users')
  } catch (err) {
    if (epoch !== listEpoch || err?.aborted) return
    const kind = classifyAdminError(err)
    const msg = formatAdminError(err, '无法加载用户列表，请重试')
    loadErrorKind.value = kind
    loadError.value = msg
    emit('load-error', { source: 'users', kind, message: msg })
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
    loadUsers()
  }, 300)
}

function searchNow() {
  if (searchTimer !== null) clearTimeout(searchTimer)
  page.value = 1
  loadUsers()
}

function clearSearch() {
  query.value = ''
  searchNow()
}

function onFilterChange() {
  page.value = 1
  loadUsers()
}

function goPage(nextPage) {
  if (nextPage < 1 || nextPage === page.value) return
  page.value = nextPage
  cancelEditQuota()
  loadUsers()
}

function startEditQuota(u) {
  editingQuotaId.value = u.id
  quotaError.value = ''
  const orig = u.quotaBytes === null || u.quotaBytes === undefined ? null : Math.round(Number(u.quotaBytes))
  quotaOriginalBytes.value = Number.isFinite(orig) ? orig : null
  const draft = bytesToQuotaDraft(u.quotaBytes, { defaultUnit: 'MB', allowNull: true })
  quotaDraftValue.value = draft.value
  quotaDraftUnit.value = draft.unit
}

function cancelEditQuota() {
  editingQuotaId.value = null
  quotaDraftValue.value = ''
  quotaDraftUnit.value = 'MB'
  quotaOriginalBytes.value = null
  quotaError.value = ''
}

function onQuotaUnitChange(nextUnit) {
  quotaDraftValue.value = convertQuotaUnit(quotaDraftValue.value, quotaDraftUnit.value, nextUnit)
  quotaDraftUnit.value = nextUnit
  quotaError.value = ''
}

function resetQuotaToDefault() {
  quotaDraftValue.value = ''
  quotaError.value = ''
}

async function saveUserQuota(u) {
  quotaError.value = ''
  const parsed = parseQuotaDraft(quotaDraftValue.value, quotaDraftUnit.value, { allowEmpty: true })
  if (!parsed.ok) {
    quotaError.value = parsed.error
    return
  }
  const quotaBytes = parsed.bytes
  if (quotaBytes === quotaOriginalBytes.value) {
    cancelEditQuota()
    return
  }
  if (quotaBytes === 0) {
    const confirmed = await dialog.confirm({
      title: '确认将该玩家配额设为不限？',
      message: `将 ${u.username} 的存储配额设为 0（不限）后，该玩家可无限上传游戏，可能占用大量磁盘空间。`,
      confirmText: '确认设为不限',
      danger: true,
    })
    if (!confirmed) return
  }

  busyId.value = u.id
  try {
    const updated = await api.adminUpdateUser(u.id, { quotaBytes })
    u.quotaBytes = updated && 'quotaBytes' in updated ? updated.quotaBytes : quotaBytes
    cancelEditQuota()
    toast.success(`已更新 ${u.username} 的配额`)
    emit('mutated', { kind: 'user-quota' })
  } catch (err) {
    const msg = formatAdminError(err, '更新配额失败')
    quotaError.value = msg
    toast.error(msg)
  } finally {
    busyId.value = null
  }
}

async function toggleRole(u) {
  const nextRole = u.role === 'admin' ? 'user' : 'admin'
  const toAdmin = nextRole === 'admin'
  const confirmed = await dialog.confirm({
    title: toAdmin ? `设为管理员：${u.username}` : `降为玩家：${u.username}`,
    message: toAdmin
      ? `确定将 ${u.username} 设为管理员吗？管理员拥有全站管理权限且不限存储配额，变更后对方所有设备将立即下线并需重新登录。`
      : `确定将 ${u.username} 降为普通玩家吗？降级后将失去后台权限并受存储配额限制，对方所有设备将立即下线。`,
    confirmText: toAdmin ? '设为管理员' : '确认降级',
    danger: !toAdmin,
  })
  if (!confirmed) return

  busyId.value = u.id
  try {
    const updated = await api.adminUpdateUser(u.id, { role: nextRole })
    u.role = updated?.role || nextRole
    if (editingQuotaId.value === u.id && u.role === 'admin') cancelEditQuota()
    toast.success(`已将 ${u.username} 调整为${u.role === 'admin' ? '管理员' : '玩家'}`)
    emit('mutated', { kind: 'user-role' })
  } catch (err) {
    toast.error(formatAdminError(err, '修改角色失败'))
  } finally {
    busyId.value = null
  }
}

async function toggleDisabled(u) {
  const disabling = !isUserDisabled(u)
  const confirmed = await dialog.confirm({
    title: disabling ? `禁用账号：${u.username}` : `解禁账号：${u.username}`,
    message: disabling
      ? `禁用后该账号将无法登录，所有在线设备会被立即踢下线，其主持的房间会被关闭，名下在架游戏也会被下架（后续解禁不会自动恢复游戏）。`
      : `确定解除 ${u.username} 的禁用状态吗？解禁后该账号可重新登录，但此前被下架的游戏不会自动恢复上架。`,
    confirmText: disabling ? '确认禁用' : '确认解禁',
    danger: disabling,
  })
  if (!confirmed) return

  busyId.value = u.id
  try {
    const updated = await api.adminUpdateUser(u.id, { disabled: disabling })
    u.disabled = updated?.disabled ?? disabling
    u.status = updated?.status ?? (disabling ? 0 : 1)
    toast.success(disabling ? `已禁用 ${u.username}` : `已解禁 ${u.username}`)
    emit('mutated', { kind: disabling ? 'user-disabled' : 'user-enabled' })
    if (statusFilter.value !== 'all') loadUsers()
  } catch (err) {
    toast.error(formatAdminError(err, disabling ? '禁用失败' : '解禁失败'))
  } finally {
    busyId.value = null
  }
}

async function resetPassword(u) {
  const confirmed = await dialog.confirm({
    title: `重置密码：${u.username}`,
    message: `确定为 ${u.username} 生成一次性新密码吗？原密码将立即失效，且该玩家所有已登录设备与联机连接都会被断开。`,
    confirmText: '重置密码',
    danger: true,
  })
  if (!confirmed) return

  busyId.value = u.id
  try {
    const res = await api.adminResetUserPassword(u.id)
    if (!res?.password) {
      throw new Error('接口未返回新密码，请重试')
    }
    resetPwResult.value = { username: u.username, password: res.password }
    toast.success(`已为 ${u.username} 重置密码`)
  } catch (err) {
    toast.error(formatAdminError(err, '重置密码失败'))
  } finally {
    busyId.value = null
  }
}

defineExpose({ reload: loadUsers })

onMounted(loadUsers)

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

.filter-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.search-wrap {
  display: flex;
  align-items: center;
  gap: 6px;
}
.filter-input { width: 220px; }
.filter-select { width: 128px; }

.state-box { display: flex; flex-direction: column; gap: 10px; }
.skel-row { height: 52px; width: 100%; }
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
  grid-template-columns: minmax(140px, 1.2fr) minmax(130px, 0.9fr) minmax(200px, 1.4fr) minmax(136px, 0.9fr) minmax(240px, auto);
  gap: 12px;
  align-items: center;
  padding: 12px 14px;
  border-radius: var(--r-md);
  border: 1px solid transparent;
  transition: background var(--t-fast);
}
.trow:not(.trow-head):hover { background: var(--bg-2); }
.trow.is-disabled { opacity: 0.82; }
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
.u-meta { display: flex; flex-direction: column; min-width: 0; gap: 2px; }
.u-username {
  font-size: 14px;
  font-weight: 600;
  color: var(--text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.self-tag {
  font-size: 11px;
  color: var(--text-secondary);
}
.avatar {
  width: 32px;
  height: 32px;
  border-radius: 50%;
  background: var(--accent-btn, var(--accent));
  color: var(--avatar-text, #fff);
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 13px;
  font-weight: 700;
  flex-shrink: 0;
}

.badge-group { display: flex; flex-wrap: wrap; gap: 6px; }
.pill-tag {
  display: inline-flex;
  align-items: center;
  padding: 3px 10px;
  border-radius: var(--r-pill);
  font-size: 12px;
  font-weight: 600;
}
.pill-admin { background: var(--accent-soft); color: var(--accent); }
.pill-member { background: var(--bg-3); color: var(--text-secondary); }
.pill-active { background: color-mix(in srgb, var(--success) 14%, transparent); color: var(--success-text); }
.pill-disabled { background: color-mix(in srgb, var(--error) 14%, transparent); color: var(--error-text); }

.quota-col { min-width: 0; }
.quota-readout, .time-col {
  font-size: 13px;
  color: var(--text-secondary);
  min-width: 0;
  overflow-wrap: anywhere;
}
.cell-label { display: none; font-size: 12px; color: var(--text-secondary); margin-right: 6px; }

.quota-edit-wrap { display: flex; flex-direction: column; gap: 6px; }
.quota-edit-inline { display: flex; align-items: center; gap: 6px; }
.quota-inline-input { flex: 1; min-width: 90px; height: 32px; padding: 0 8px; font-size: 13px; }
.quota-unit-select { width: 78px; height: 32px; padding: 0 6px; font-size: 13px; flex-shrink: 0; }
.quota-edit-actions { display: flex; flex-wrap: wrap; gap: 6px; }
.quota-note { margin: 0; font-size: 11px; color: var(--text-secondary); }
.field-err { margin: 0; font-size: 12px; font-weight: 500; color: var(--error-text); }

.actions { display: flex; gap: 6px; justify-content: flex-end; flex-wrap: wrap; }
.btn-unban {
  color: var(--success-text);
  border-color: color-mix(in srgb, var(--success) 45%, var(--border-strong));
}
.btn-unban:hover:not(:disabled) {
  background: color-mix(in srgb, var(--success) 10%, transparent);
}

@media (max-width: 1080px) {
  .trow-head { display: none; }
  .trow-users {
    grid-template-columns: 1fr auto;
    gap: 10px 12px;
    padding: 14px;
    background: var(--bg-1);
    border-color: var(--border);
  }
  .trow-users:not(.trow-head):hover { background: var(--bg-1); }
  .quota-col, .time-col, .actions {
    grid-column: 1 / -1;
  }
  .cell-label { display: inline; }
  .actions { justify-content: flex-start; padding-top: 4px; border-top: 1px dashed var(--border); }
}
@media (max-width: 600px) {
  .panel { padding: 14px; }
  .filter-bar, .search-wrap { width: 100%; }
  .filter-input { flex: 1; width: auto; min-width: 0; }
  .filter-select { width: 100%; }
}
@media (max-width: 768px), (pointer: coarse) {
  .action-btn, .touch-btn, .clear-btn { min-height: 44px; padding: 0 14px; }
  .filter-input, .filter-select, .quota-inline-input, .quota-unit-select { min-height: 44px; }
}
</style>
