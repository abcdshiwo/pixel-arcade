<template>
  <Transition name="slide">
    <aside
      v-if="open"
      ref="drawerRef"
      class="save-drawer"
      role="dialog"
      aria-label="存档管理"
      data-testid="save-drawer"
      @click.stop
    >
      <header class="sd-head">
        <div class="sd-title-wrap">
          <h3 class="sd-title">存档管理</h3>
          <span
            v-if="sramInfo?.exists"
            class="sd-sram-badge"
            :class="{
              'is-pending': sramInfo.pendingSync,
              'is-conflict': sramInfo.hasConflict,
            }"
            :title="sramBadgeTitle"
          >
            {{ sramBadgeText }}
          </span>
        </div>
        <button class="sd-close" type="button" aria-label="关闭存档管理" @click="$emit('close')">×</button>
      </header>

      <div class="sd-bar">
        <label class="sd-auto-toggle">
          <input
            type="checkbox"
            data-testid="auto-save-toggle"
            :checked="autoSaveOnExit"
            @change="$emit('update:autoSaveOnExit', $event.target.checked)"
          />
          <span>退出时自动存档</span>
        </label>

        <button
          class="sd-import-btn"
          type="button"
          data-testid="import-state-btn"
          :disabled="busySlot !== null"
          @click="triggerImport"
        >
          导入至槽位 {{ activeManualSlot }}
        </button>
        <input
          ref="importInputRef"
          type="file"
          accept=".state,application/octet-stream"
          hidden
          @change="onFileSelected"
        />
      </div>

      <div class="sd-scroll">
        <!-- Offline / load error banner -->
        <div v-if="loadError" class="sd-banner sd-banner-warn" role="alert" data-testid="save-load-error">
          <p class="sd-banner-text">{{ loadError }}</p>
          <button type="button" class="sd-btn sd-btn-sm" data-testid="save-retry-btn" @click="$emit('retry')">
            重试
          </button>
        </div>

        <!-- Pending sync banner -->
        <div v-if="pendingCount > 0 && isAuthenticated" class="sd-banner sd-banner-info" data-testid="save-pending-banner">
          <p class="sd-banner-text">有 {{ pendingCount }} 项改动待同步至云端</p>
          <button
            type="button"
            class="sd-btn sd-btn-primary sd-btn-sm"
            data-testid="save-sync-btn"
            :disabled="syncingPending"
            @click="$emit('sync-pending')"
          >
            {{ syncingPending ? '同步中…' : '立即同步' }}
          </button>
        </div>

        <!-- SRAM guard banner after loading old save state -->
        <div v-if="sramGuard?.active" class="sd-banner sd-banner-warn" data-testid="sram-guard-banner">
          <p class="sd-banner-text">
            已读取历史存档，游戏内存档自动覆盖已暂停，以免覆盖较新进度。
          </p>
          <div class="sd-banner-actions">
            <button
              v-if="sramGuard.dirtyBytes"
              type="button"
              class="sd-btn sd-btn-danger sd-btn-sm"
              data-testid="sram-overwrite-btn"
              @click="$emit('accept-sram-overwrite')"
            >
              覆盖云端
            </button>
            <button
              type="button"
              class="sd-btn sd-btn-sm"
              data-testid="sram-keep-btn"
              @click="$emit('reject-sram-overwrite')"
            >
              保留原有
            </button>
          </div>
        </div>

        <!-- Conflict resolution section -->
        <section v-if="conflictList.length > 0" class="sd-conflicts" aria-label="存档冲突" data-testid="save-conflicts">
          <div
            v-for="c in conflictList"
            :key="`conflict-${c.slot}`"
            class="sd-conflict-card"
            :data-testid="`conflict-card-${c.slot}`"
          >
            <div class="sd-conflict-title">
              {{ conflictLabel(c.slot) }} 存在版本冲突
            </div>
            <p class="sd-conflict-desc">{{ c.errorMessage }}</p>
            <div class="sd-conflict-compare">
              <div>
                <strong>本地：</strong>
                <template v-if="c.kind === 'delete'">待删除</template>
                <template v-else-if="c.localRecord?.size">
                  {{ fmtTime(c.localRecord.updatedAt, { withSeconds: true }) }} · {{ fmtSize(c.localRecord.size) }}
                </template>
                <template v-else>—</template>
              </div>
              <div>
                <strong>云端：</strong>
                <template v-if="c.cloudMeta?.deletedAt">已删除</template>
                <template v-else-if="c.cloudMeta?.size != null">
                  {{ fmtTime(c.cloudMeta.updatedAt, { withSeconds: true }) }} · {{ fmtSize(c.cloudMeta.size) }}
                </template>
                <template v-else>未知</template>
              </div>
            </div>
            <div class="sd-actions">
              <button
                type="button"
                class="sd-btn sd-btn-primary"
                :data-testid="`conflict-keep-local-${c.slot}`"
                @click="$emit('resolve-conflict', c.slot, 'local')"
              >
                {{ c.kind === 'delete' ? '仍要删除' : '保留本地' }}
              </button>
              <button
                type="button"
                class="sd-btn"
                :data-testid="`conflict-keep-cloud-${c.slot}`"
                @click="$emit('resolve-conflict', c.slot, 'cloud')"
              >
                {{ c.cloudMeta?.deletedAt ? '按云端删除' : '保留云端' }}
              </button>
              <button
                v-if="c.localRecord?.bytes?.byteLength"
                type="button"
                class="sd-btn"
                :data-testid="`conflict-export-local-${c.slot}`"
                @click="$emit('resolve-conflict', c.slot, 'export')"
              >
                导出本地
              </button>
            </div>
          </div>
        </section>

        <!-- Loading state -->
        <div v-if="loading && !hasAnyLoadedSlot" class="sd-state" data-testid="save-loading">
          正在读取存档列表…
        </div>

        <!-- Slots list -->
        <div v-else class="sd-list">
          <div
            v-for="s in slots"
            :key="s.slot"
            class="sd-card"
            :class="{
              active: s.slot === activeManualSlot,
              empty: !s.exists && !s.pendingDelete,
              'has-conflict': s.hasConflict,
            }"
            :data-testid="`save-slot-card-${s.slot}`"
            @click="!s.isAuto && $emit('select-slot', s.slot)"
          >
            <div class="sd-thumb">
              <img
                v-if="s.hasThumbnail && s.thumbnailUrl"
                :src="s.thumbnailUrl"
                :alt="`${s.label} 截图`"
                loading="lazy"
              />
              <span v-else class="sd-thumb-placeholder">
                {{ s.isAuto ? 'AUTO' : `#${s.slot}` }}
              </span>
            </div>

            <div class="sd-meta">
              <div class="sd-meta-top">
                <span class="sd-label">{{ s.label }}</span>
                <span v-if="s.slot === activeManualSlot" class="sd-tag sd-tag-hotkey">F5</span>
                <span v-if="s.hasConflict" class="sd-tag src-conflict">冲突</span>
                <span v-else-if="s.pendingDelete" class="sd-tag src-pending">待删除</span>
                <span v-else-if="s.memoryOnly" class="sd-tag src-conflict">仅内存</span>
                <span v-else-if="s.syncRejectedReason" class="sd-tag src-conflict" :title="s.syncRejectedReason">未上云</span>
                <span v-else-if="s.pendingSync" class="sd-tag src-pending">待同步</span>
                <span v-else-if="s.exists && s.source" class="sd-tag" :class="`src-${s.source}`">
                  {{ s.source === 'cloud' ? '云端' : '本地' }}
                </span>
              </div>
              <div class="sd-meta-sub">
                <template v-if="s.pendingDelete && !s.hasConflict">
                  离线已标记删除 · 联网后同步
                </template>
                <template v-else-if="s.syncRejectedReason">
                  {{ s.syncRejectedReason }}
                </template>
                <template v-else-if="s.memoryOnly">
                  存储空间已满，请立即导出备份 · {{ fmtSize(s.size) }}
                </template>
                <template v-else-if="s.exists">
                  {{ fmtTime(s.updatedAt, { withSeconds: true }) }} · {{ fmtSize(s.size) }}
                </template>
                <template v-else>
                  {{ s.isAuto ? '退出或切后台时自动存档' : '空槽位 · 点击保存进度' }}
                </template>
              </div>

              <div class="sd-actions" @click.stop>
                <button
                  v-if="!s.isAuto"
                  type="button"
                  class="sd-btn sd-btn-primary"
                  :data-testid="`save-btn-${s.slot}`"
                  :disabled="busySlot !== null"
                  @click="$emit('save-slot', s.slot)"
                >
                  {{ busySlot === s.slot ? '处理中…' : (s.exists && !s.pendingDelete ? '覆盖' : '保存') }}
                </button>
                <button
                  v-if="s.exists && !s.pendingDelete"
                  type="button"
                  class="sd-btn"
                  :data-testid="`load-btn-${s.slot}`"
                  :disabled="busySlot !== null"
                  @click="$emit('load-slot', s.slot)"
                >
                  读取
                </button>
                <button
                  v-if="s.exists && !s.pendingDelete"
                  type="button"
                  class="sd-btn"
                  :data-testid="`export-btn-${s.slot}`"
                  :disabled="busySlot !== null"
                  @click="$emit('export-slot', s.slot)"
                >
                  导出
                </button>
                <button
                  v-if="s.exists && !s.pendingDelete"
                  type="button"
                  class="sd-btn sd-btn-danger"
                  :data-testid="`delete-btn-${s.slot}`"
                  :disabled="busySlot !== null"
                  @click="$emit('delete-slot', s.slot)"
                >
                  删除
                </button>
              </div>
            </div>
          </div>
        </div>

        <!-- Other versions saves (/api/saves/mine) -->
        <section v-if="isAuthenticated" class="sd-other" data-testid="other-saves-section">
          <button
            type="button"
            class="sd-other-toggle"
            :aria-expanded="String(showOtherSaves)"
            data-testid="other-saves-toggle"
            @click="toggleOtherSaves"
          >
            <span>其他版本存档</span>
            <span class="sd-other-count">{{ otherVersionSaves.length }}</span>
          </button>

          <div v-if="showOtherSaves" class="sd-other-body">
            <p class="sd-other-note">存档按游戏版本和模拟器严格隔离，换版本后可在此找回并导出旧存档。</p>
            <div v-if="otherSavesLoading" class="sd-state">正在加载其他版本存档…</div>
            <div v-else-if="otherSavesError" class="sd-banner sd-banner-warn" role="alert">
              <p class="sd-banner-text">{{ otherSavesError }}</p>
              <button type="button" class="sd-btn sd-btn-sm" @click="$emit('refresh-other-saves')">重试</button>
            </div>
            <div v-else-if="otherVersionSaves.length === 0" class="sd-state">暂无其他版本的存档</div>
            <div v-else class="sd-other-list">
              <div
                v-for="item in otherVersionSaves"
                :key="item.id"
                class="sd-other-card"
                :data-testid="`other-save-${item.id}`"
              >
                <div class="sd-meta">
                  <div class="sd-meta-top">
                    <span class="sd-label">{{ item.slot === 0 ? '自动存档' : `槽位 ${item.slot}` }}</span>
                    <span class="sd-tag src-local">构建 #{{ item.romBuildId }}</span>
                    <span v-if="!item.romAvailable" class="sd-tag src-conflict">游戏已下架</span>
                  </div>
                  <div class="sd-meta-sub" :title="item.coreName ? `模拟器：${item.coreName}` : undefined">
                    {{ fmtTime(item.updatedAt, { withSeconds: true }) }} · {{ fmtSize(item.size) }}
                  </div>
                  <div class="sd-actions">
                    <button
                      type="button"
                      class="sd-btn"
                      :data-testid="`other-export-${item.id}`"
                      @click="$emit('export-other-save', item)"
                    >
                      导出
                    </button>
                    <button
                      type="button"
                      class="sd-btn sd-btn-danger"
                      :data-testid="`other-delete-${item.id}`"
                      @click="$emit('delete-other-save', item)"
                    >
                      删除
                    </button>
                  </div>
                </div>
              </div>
            </div>
          </div>
        </section>
      </div>
    </aside>
  </Transition>
</template>

<script setup>
import { computed, ref } from 'vue'
import { useFocusTrap } from '../../composables/useFocusTrap.js'
import { fmtSize, fmtTime } from '../../utils/format.js'

const props = defineProps({
  open: { type: Boolean, default: false },
  slots: { type: Array, default: () => [] },
  sramInfo: { type: Object, default: () => ({ exists: false }) },
  activeManualSlot: { type: Number, default: 1 },
  autoSaveOnExit: { type: Boolean, default: true },
  busySlot: { type: Number, default: null },
  loading: { type: Boolean, default: false },
  loadError: { type: String, default: null },
  conflicts: { type: Object, default: () => ({}) },
  pendingCount: { type: Number, default: 0 },
  syncingPending: { type: Boolean, default: false },
  sramGuard: { type: Object, default: () => ({ active: false, slot: null, dirtyBytes: null }) },
  otherVersionSaves: { type: Array, default: () => [] },
  otherSavesLoading: { type: Boolean, default: false },
  otherSavesError: { type: String, default: null },
  isAuthenticated: { type: Boolean, default: false },
})

const emit = defineEmits([
  'close',
  'save-slot',
  'load-slot',
  'delete-slot',
  'export-slot',
  'import-file',
  'select-slot',
  'update:autoSaveOnExit',
  'retry',
  'sync-pending',
  'resolve-conflict',
  'accept-sram-overwrite',
  'reject-sram-overwrite',
  'refresh-other-saves',
  'export-other-save',
  'delete-other-save',
])

const drawerRef = ref(null)
const importInputRef = ref(null)
const showOtherSaves = ref(false)

useFocusTrap(drawerRef, {
  enabled: computed(() => props.open),
  onEscape: () => emit('close'),
})

const conflictList = computed(() => Object.values(props.conflicts || {}))
const hasAnyLoadedSlot = computed(() => props.slots.some((s) => s.exists || s.pendingDelete))

const sramBadgeText = computed(() => {
  if (props.sramInfo?.hasConflict) return '游戏内存档冲突'
  if (props.sramInfo?.pendingSync) return '游戏内存档待同步'
  return '游戏内存档已同步'
})

const sramBadgeTitle = computed(() => {
  if (props.sramInfo?.hasConflict) return '游戏内存档在云端和本地出现冲突，请在下方选择保留哪一份'
  if (props.sramInfo?.pendingSync) return '游戏内存档已暂存本地，恢复联网后自动同步'
  return '游戏内自带存档已自动保护并同步'
})

function conflictLabel(slot) {
  if (slot === -1) return '游戏内存档'
  if (slot === 0) return '自动存档'
  return `槽位 ${slot}`
}

function triggerImport() {
  importInputRef.value?.click?.()
}

function onFileSelected(e) {
  const file = e.target.files?.[0]
  if (e.target) e.target.value = ''
  if (!file) return
  emit('import-file', { slot: props.activeManualSlot || 1, file })
}

function toggleOtherSaves() {
  showOtherSaves.value = !showOtherSaves.value
  if (showOtherSaves.value) {
    emit('refresh-other-saves')
  }
}
</script>

<style scoped>
.save-drawer {
  position: fixed;
  right: max(12px, env(safe-area-inset-right));
  top: max(56px, env(safe-area-inset-top));
  bottom: max(12px, env(safe-area-inset-bottom));
  width: 368px;
  max-width: calc(100vw - 16px);
  box-sizing: border-box;
  background: rgba(20, 20, 24, 0.96);
  backdrop-filter: blur(20px);
  -webkit-backdrop-filter: blur(20px);
  border: 1px solid rgba(255, 255, 255, 0.14);
  border-radius: 16px;
  display: flex;
  flex-direction: column;
  color: #f5f5f7;
  z-index: 60;
  box-shadow: 0 24px 64px rgba(0, 0, 0, 0.6);
  overflow: hidden;
}
.sd-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 12px 14px;
  border-bottom: 1px solid rgba(255, 255, 255, 0.1);
  flex-shrink: 0;
}
.sd-title-wrap {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  min-width: 0;
}
.sd-title {
  margin: 0;
  font-size: 15px;
  font-weight: 600;
  color: #f5f5f7;
}
.sd-sram-badge {
  font-size: 11px;
  padding: 2px 8px;
  border-radius: 999px;
  background: rgba(22, 163, 74, 0.28);
  color: #86efac;
  font-weight: 600;
}
.sd-sram-badge.is-pending {
  background: rgba(202, 138, 4, 0.3);
  color: #fef08a;
}
.sd-sram-badge.is-conflict {
  background: rgba(194, 65, 12, 0.45);
  color: #fed7aa;
}
.sd-close {
  width: 36px;
  height: 36px;
  min-width: 36px;
  min-height: 36px;
  border-radius: 50%;
  background: rgba(255, 255, 255, 0.08);
  color: #e4e4e7;
  border: 1px solid rgba(255, 255, 255, 0.12);
  cursor: pointer;
  font-size: 20px;
  line-height: 1;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}
.sd-close:hover {
  background: rgba(255, 255, 255, 0.18);
  color: #fff;
}
.sd-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px;
  padding: 10px 14px;
  border-bottom: 1px solid rgba(255, 255, 255, 0.08);
  font-size: 12px;
  flex-shrink: 0;
}
.sd-auto-toggle {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  color: #e4e4e7;
  cursor: pointer;
  min-height: 36px;
}
.sd-import-btn {
  padding: 6px 12px;
  min-height: 36px;
  border-radius: 8px;
  border: 1px solid rgba(255, 255, 255, 0.2);
  background: rgba(255, 255, 255, 0.1);
  color: #f5f5f7;
  font-size: 12px;
  font-weight: 500;
  font-family: inherit;
  cursor: pointer;
  white-space: nowrap;
}
.sd-import-btn:hover:not(:disabled) {
  background: rgba(255, 255, 255, 0.18);
}
.sd-import-btn:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}
.sd-scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  overflow-x: hidden;
  padding: 10px 12px 14px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.sd-banner {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px;
  padding: 10px 12px;
  border-radius: 10px;
  font-size: 12px;
  line-height: 1.45;
}
.sd-banner-warn {
  background: rgba(124, 45, 18, 0.65);
  border: 1px solid rgba(251, 146, 60, 0.45);
  color: #ffedd5;
}
.sd-banner-info {
  background: rgba(30, 58, 138, 0.6);
  border: 1px solid rgba(96, 165, 250, 0.45);
  color: #dbeafe;
}
.sd-banner-text {
  margin: 0;
  flex: 1;
  min-width: 140px;
}
.sd-banner-actions {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
}
.sd-conflicts {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.sd-conflict-card {
  padding: 10px 12px;
  border-radius: 12px;
  background: rgba(124, 45, 18, 0.55);
  border: 1px solid rgba(251, 146, 60, 0.55);
  color: #ffedd5;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.sd-conflict-title {
  font-size: 13px;
  font-weight: 700;
  color: #fed7aa;
}
.sd-conflict-desc {
  margin: 0;
  font-size: 12px;
  line-height: 1.4;
}
.sd-conflict-compare {
  font-size: 12px;
  color: #ffedd5;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.sd-state {
  padding: 18px 12px;
  text-align: center;
  font-size: 13px;
  color: #cbd5e1;
}
.sd-list {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.sd-card {
  display: flex;
  gap: 10px;
  padding: 10px;
  border-radius: 12px;
  background: rgba(255, 255, 255, 0.05);
  border: 1px solid rgba(255, 255, 255, 0.1);
  transition: border-color 0.16s ease, background 0.16s ease;
  min-width: 0;
}
.sd-card.active {
  border-color: rgba(34, 211, 238, 0.75);
  background: rgba(14, 116, 144, 0.18);
}
.sd-card.has-conflict {
  border-color: rgba(251, 146, 60, 0.65);
}
.sd-thumb {
  width: 68px;
  height: 51px;
  border-radius: 8px;
  overflow: hidden;
  background: #0b0b0d;
  border: 1px solid rgba(255, 255, 255, 0.12);
  flex-shrink: 0;
  display: flex;
  align-items: center;
  justify-content: center;
}
.sd-thumb img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  image-rendering: pixelated;
}
.sd-thumb-placeholder {
  font-family: ui-monospace, monospace;
  font-size: 11px;
  font-weight: 700;
  color: #b4b4bc;
  letter-spacing: 0.06em;
}
.sd-meta {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.sd-meta-top {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 5px;
}
.sd-label {
  font-size: 13px;
  font-weight: 600;
  color: #f5f5f7;
}
.sd-tag {
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 4px;
  font-weight: 600;
}
.sd-tag-hotkey {
  background: rgba(14, 116, 144, 0.65);
  color: #CFFAFE;
  font-family: ui-monospace, monospace;
}
.src-cloud {
  background: rgba(3, 105, 161, 0.45);
  color: #bae6fd;
}
.src-local {
  background: rgba(255, 255, 255, 0.16);
  color: #f4f4f5;
}
.src-pending {
  background: rgba(161, 98, 7, 0.5);
  color: #fef08a;
}
.src-conflict {
  background: rgba(154, 52, 18, 0.7);
  color: #fed7aa;
}
.sd-meta-sub {
  font-size: 12px;
  color: #cbd5e1;
  word-break: break-word;
}
.sd-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-top: 4px;
}
.sd-btn {
  padding: 5px 11px;
  min-height: 32px;
  border-radius: 7px;
  border: 1px solid rgba(255, 255, 255, 0.18);
  background: rgba(255, 255, 255, 0.1);
  color: #f5f5f7;
  font-size: 12px;
  font-weight: 500;
  font-family: inherit;
  cursor: pointer;
}
.sd-btn-sm {
  padding: 4px 10px;
}
.sd-btn:hover:not(:disabled) {
  background: rgba(255, 255, 255, 0.2);
}
.sd-btn:disabled {
  opacity: 0.48;
  cursor: not-allowed;
}
.sd-btn-primary {
  background: #0E7490;
  border-color: #0E7490;
  color: #ffffff;
}
.sd-btn-primary:hover:not(:disabled) {
  background: #0B5C73;
}
.sd-btn-danger {
  background: rgba(153, 27, 27, 0.45);
  color: #fecaca;
  border-color: rgba(248, 113, 113, 0.45);
}
.sd-btn-danger:hover:not(:disabled) {
  background: rgba(185, 28, 28, 0.65);
  color: #fff;
}
.sd-other {
  border-top: 1px solid rgba(255, 255, 255, 0.1);
  padding-top: 10px;
}
.sd-other-toggle {
  width: 100%;
  min-height: 40px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 8px 12px;
  border-radius: 10px;
  border: 1px solid rgba(255, 255, 255, 0.14);
  background: rgba(255, 255, 255, 0.06);
  color: #f5f5f7;
  font-size: 13px;
  font-weight: 600;
  font-family: inherit;
  cursor: pointer;
}
.sd-other-toggle:hover {
  background: rgba(255, 255, 255, 0.12);
}
.sd-other-count {
  padding: 1px 8px;
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.16);
  color: #f5f5f7;
  font-size: 12px;
}
.sd-other-body {
  margin-top: 8px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.sd-other-note {
  margin: 0;
  font-size: 12px;
  color: #cbd5e1;
  line-height: 1.45;
}
.sd-other-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.sd-other-card {
  padding: 10px;
  border-radius: 10px;
  background: rgba(255, 255, 255, 0.04);
  border: 1px solid rgba(255, 255, 255, 0.1);
}

.slide-enter-active,
.slide-leave-active {
  transition: transform 0.2s ease, opacity 0.2s ease;
}
.slide-enter-from,
.slide-leave-to {
  transform: translateX(14px);
  opacity: 0;
}

@media (max-width: 768px), (pointer: coarse) {
  .sd-close,
  .sd-import-btn,
  .sd-btn,
  .sd-auto-toggle,
  .sd-other-toggle {
    min-height: 44px;
    min-width: 44px;
  }
}

@media (max-width: 600px) {
  .save-drawer {
    left: max(8px, env(safe-area-inset-left));
    right: max(8px, env(safe-area-inset-right));
    width: auto;
    max-width: none;
    top: max(50px, env(safe-area-inset-top));
    bottom: max(8px, env(safe-area-inset-bottom));
  }
  .sd-thumb {
    width: 56px;
    height: 42px;
  }
}
</style>
