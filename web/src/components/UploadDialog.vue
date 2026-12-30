<template>
  <Teleport to="body">
    <div class="mask" @click.self="onMaskClick">
      <div
        ref="dialogRef"
        class="dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="upload-dialog-title"
        data-testid="upload-dialog"
      >
        <header class="dh">
          <h3 id="upload-dialog-title">
            上传游戏<span v-if="isBatchMode" class="dh-count">（批量 {{ queue.length }} 个）</span>
          </h3>
          <button
            type="button"
            class="btn btn-ghost btn-icon btn-sm close-btn"
            :disabled="uploading"
            aria-label="关闭"
            @click="$emit('close')"
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round"><path d="M18 6 6 18M6 6l12 12"/></svg>
          </button>
        </header>

        <div
          v-if="!isUserAdmin && quotaBytes > 0"
          class="quota-card"
          :class="{ 'is-over': isOverQuota, 'is-warn': !isOverQuota && quotaPercent >= 85 }"
          data-testid="upload-quota-bar"
        >
          <div class="quota-meta">
            <span>存储空间：已用 {{ fmtSize(usedBytes) }} / {{ fmtSize(quotaBytes) }}</span>
            <span class="mono">
              <template v-if="queuedBytes > 0">待上传 {{ fmtSize(queuedBytes) }} · </template>{{ quotaPercent }}%
            </span>
          </div>
          <div
            class="quota-track"
            role="progressbar"
            aria-label="存储空间使用进度"
            :aria-valuenow="quotaPercent"
            aria-valuemin="0"
            aria-valuemax="100"
          >
            <div class="quota-fill" :style="{ width: `${quotaPercent}%` }"></div>
          </div>
          <div v-if="remainingQuotaBytes >= 0" class="quota-sub">
            剩余可用 {{ fmtSize(remainingQuotaBytes) }}
          </div>
        </div>

        <div
          class="drop"
          :class="{ dragging, 'has-file': queue.length > 0 }"
          :role="queue.length === 0 ? 'button' : undefined"
          :tabindex="queue.length === 0 ? 0 : undefined"
          :aria-label="queue.length === 0 ? '选择或拖拽游戏文件上传' : undefined"
          @click="onDropZoneClick"
          @keydown.enter.prevent="onDropZoneKey"
          @keydown.space.prevent="onDropZoneKey"
          @dragover.prevent="dragging = true"
          @dragleave="dragging = false"
          @drop.prevent="onDrop"
        >
          <input ref="fileInput" type="file" multiple class="sr-only" tabindex="-1" @change="onFile" />

          <template v-if="queue.length === 0">
            <div class="drop-icon" aria-hidden="true">
              <svg width="28" height="28" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="17 8 12 3 7 8"/><line x1="12" y1="3" x2="12" y2="15"/></svg>
            </div>
            <p class="drop-title">拖拽一个或多个游戏文件到此处</p>
            <p class="drop-sub">或点击选择（支持多选批量入队）· 单文件最大 {{ fmtSize(maxBytes) }}</p>
          </template>

          <template v-else-if="!isBatchMode && singleItem">
            <div class="file-row">
              <div class="file-icon mono" aria-hidden="true">{{ extBadge(singleItem.file.name) }}</div>
              <div class="file-meta">
                <div class="fn" :title="singleItem.file.name">{{ singleItem.file.name }}</div>
                <div class="fs">
                  {{ fmtSize(singleItem.file.size) }}
                  <span v-if="singleItem.status === 'uploading'" class="inline-status uploading"> · 上传中 {{ singleItem.progress }}%</span>
                  <span v-else-if="singleItem.status === 'done'" class="inline-status done"> · 已完成</span>
                  <span v-else-if="singleItem.status === 'skipped'" class="inline-status warn"> · 已跳过</span>
                </div>
              </div>
              <div class="file-row-actions">
                <button
                  type="button"
                  class="btn btn-sm"
                  :disabled="uploading"
                  @click.stop="openFilePicker"
                >
                  + 添加更多
                </button>
                <button
                  type="button"
                  class="btn btn-ghost btn-icon btn-sm"
                  :disabled="uploading"
                  aria-label="移除"
                  @click.stop="clearQueue"
                >
                  <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round"><path d="M18 6 6 18M6 6l12 12"/></svg>
                </button>
              </div>
            </div>
            <div v-if="singleItem.status === 'uploading'" class="item-progress" aria-hidden="true">
              <div class="item-progress-fill" :style="{ width: `${singleItem.progress}%` }"></div>
            </div>
          </template>

          <template v-else>
            <div class="batch-bar" @click.stop>
              <span class="batch-stat" role="status" aria-live="polite">
                队列 {{ queue.length }} 项
                <template v-if="doneCount > 0"> · 已完成 {{ doneCount }}</template>
                <template v-if="skippedCount > 0"> · 已跳过 {{ skippedCount }}</template>
                <template v-if="failedCount > 0"> · 失败 {{ failedCount }}</template>
              </span>
              <div class="batch-actions">
                <select
                  class="batch-plat-select"
                  data-testid="batch-platform-select"
                  aria-label="统一套用平台"
                  :disabled="uploading"
                  @change="onApplyBatchPlatform($event)"
                >
                  <option value="">统一套用平台…</option>
                  <option v-for="[id] in platformList" :key="id" :value="id">
                    {{ platformFilterLabel(id) }}
                  </option>
                </select>
                <button
                  type="button"
                  class="btn btn-sm"
                  :disabled="uploading"
                  @click="openFilePicker"
                >
                  + 添加
                </button>
                <button
                  type="button"
                  class="btn btn-sm"
                  :disabled="uploading"
                  @click="clearQueue"
                >
                  清空
                </button>
              </div>
            </div>

            <div class="queue-list" @click.stop>
              <div
                v-for="item in queue"
                :key="item.id"
                class="q-row"
                :class="[`st-${item.status}`, { 'st-quota-over': itemQuotaMap.get(item.id)?.over }]"
                data-testid="upload-queue-row"
              >
                <div class="file-icon q-icon mono" aria-hidden="true">{{ extBadge(item.file.name) }}</div>
                <div class="q-main">
                  <div class="q-inputs">
                    <input
                      v-model.trim="item.title"
                      class="q-title"
                      :aria-label="`${item.file.name} 的游戏标题`"
                      :disabled="uploading || item.status === 'done' || isUnrecoverable(item)"
                      placeholder="游戏标题"
                      maxlength="128"
                      @input="item.titleDirty = true"
                    />
                    <select
                      v-if="!isUnrecoverable(item)"
                      v-model="item.platform"
                      class="q-plat"
                      :class="{ 'needs-plat': !item.platform }"
                      data-testid="queue-item-platform"
                      :aria-label="`${item.file.name} 的所属平台`"
                      :disabled="uploading || item.status === 'done'"
                      @change="onItemPlatformChange(item)"
                    >
                      <option value="">选择平台…</option>
                      <option v-for="[id, p] in platformList" :key="id" :value="id">
                        {{ p.shortLabel }}
                      </option>
                    </select>
                  </div>
                  <div v-if="item.status === 'uploading'" class="item-progress" aria-hidden="true">
                    <div class="item-progress-fill" :style="{ width: `${item.progress}%` }"></div>
                  </div>
                  <div class="q-sub">
                    <span class="q-file-meta">{{ item.file.name }} · {{ fmtSize(item.file.size) }}</span>
                    <span v-if="item.status === 'uploading'" class="q-badge uploading">{{ item.progress }}%</span>
                    <span v-else-if="item.status === 'done'" class="q-badge done">✓ 已完成</span>
                    <span v-else-if="item.status === 'skipped'" class="q-badge warn-text">已跳过</span>
                    <span v-else-if="item.status === 'error'" class="q-badge err-text">✕ {{ item.error }}</span>
                    <span v-else-if="!item.platform" class="q-badge warn-text">{{ ambiguousHint(item) }}</span>
                    <span v-else-if="itemQuotaMap.get(item.id)?.over" class="q-badge err-text">
                      超出剩余配额（还剩 {{ fmtSize(itemQuotaMap.get(item.id).remainingBefore) }}）
                    </span>
                    <span v-else-if="item.platformAmbiguous && !item.platformConfirmed" class="q-badge warn-text">
                      {{ siblingHint(item) }}
                    </span>
                  </div>
                </div>
                <div class="q-actions">
                  <button
                    v-if="item.status === 'uploading'"
                    type="button"
                    class="btn btn-sm"
                    data-testid="cancel-item-btn"
                    :aria-label="`取消上传 ${item.file.name}`"
                    @click="cancelCurrentItem"
                  >
                    取消
                  </button>
                  <button
                    v-else-if="canRetrySingleItem(item)"
                    type="button"
                    class="btn btn-sm"
                    data-testid="retry-item-btn"
                    :disabled="uploading"
                    :aria-label="`重试上传 ${item.file.name}`"
                    @click="retrySingleItem(item)"
                  >
                    重试
                  </button>
                  <button
                    v-if="item.status !== 'done' && item.status !== 'uploading'"
                    type="button"
                    class="btn btn-ghost btn-icon btn-sm"
                    :disabled="uploading"
                    aria-label="移除该文件"
                    @click="removeItem(item.id)"
                  >
                    ×
                  </button>
                </div>
              </div>
            </div>
          </template>
        </div>

        <template v-if="!isBatchMode && singleItem">
          <div class="field">
            <label class="label" for="upload-single-title">游戏标题</label>
            <input
              id="upload-single-title"
              v-model.trim="singleItem.title"
              class="input"
              maxlength="128"
              placeholder="留空使用文件名"
              :disabled="uploading || isUnrecoverable(singleItem)"
              @input="singleItem.titleDirty = true"
            />
          </div>

          <div class="field">
            <div class="label-row">
              <span class="label">平台</span>
              <span v-if="!singleItem.platform && !isUnrecoverable(singleItem)" class="label-hint warn-text">
                {{ ambiguousHint(singleItem) }}
              </span>
              <span v-else-if="singleItem.platformAmbiguous && !singleItem.platformConfirmed && !isUnrecoverable(singleItem)" class="label-hint warn-text">
                {{ siblingHint(singleItem) }}
              </span>
            </div>
            <div class="plat-grid" role="group" aria-label="选择游戏平台">
              <button
                v-for="[id, p] in platformList"
                :key="id"
                type="button"
                class="plat-btn"
                :class="{ active: singleItem.platform === id }"
                :style="{ '--pc': p.color }"
                :aria-pressed="singleItem.platform === id"
                :disabled="uploading || isUnrecoverable(singleItem)"
                @click="selectSinglePlatform(id)"
              >
                <span class="pd" aria-hidden="true"></span>
                <span>{{ p.shortLabel }}</span>
              </button>
            </div>
          </div>
        </template>

        <label class="pub-row" :class="{ disabled: !canPublishDirectly }">
          <div class="sw">
            <input
              type="checkbox"
              :checked="isPublic"
              :disabled="!canPublishDirectly || uploading"
              @change="onTogglePublic($event.target.checked)"
            />
            <span class="track"><span class="thumb"></span></span>
          </div>
          <div class="pub-text">
            <div class="pr-t">公开给所有玩家</div>
            <div class="pr-s">
              {{ canPublishDirectly
                ? '其他玩家也可以在游戏库里看到并一起玩'
                : '当前仅管理员可设为公开（自己游玩与联机建房不受限制）' }}
            </div>
          </div>
        </label>

        <template v-if="!isBatchMode">
          <label class="pub-row" :class="{ disabled: !sameCandidates.length }">
            <div class="sw">
              <input type="checkbox" v-model="asVariant" :disabled="!sameCandidates.length || uploading" />
              <span class="track"><span class="thumb"></span></span>
            </div>
            <div class="pub-text">
              <div class="pr-t">作为已有游戏的其他版本</div>
              <div class="pr-s">
                {{ sameCandidates.length
                  ? '选择原版游戏，本文件作为分支版本（如拳皇97 的 Plus / 风云再起）'
                  : '先上传一个同平台的游戏，才能挂为它的其他版本' }}
              </div>
            </div>
          </label>

          <div v-if="asVariant && sameCandidates.length" class="field variant-field">
            <label class="label" for="upload-parent-query">原版游戏</label>
            <input
              id="upload-parent-query"
              v-model="parentQuery"
              class="input"
              placeholder="搜索原版游戏（按标题或文件名）"
            />
            <div v-if="filteredParents.length" class="parent-list">
              <button
                v-for="r in filteredParents.slice(0, 8)"
                :key="r.id"
                type="button"
                class="parent-row"
                :class="{ selected: parentRomId === r.id }"
                :aria-pressed="parentRomId === r.id"
                @click="parentRomId = r.id"
              >
                <span class="parent-title">{{ r.title }}</span>
                <span class="parent-file">{{ r.fileName }}</span>
              </button>
            </div>
            <div v-else class="parent-empty">没有匹配的原版游戏</div>
            <label class="label" for="upload-version-label" style="margin-top: 10px;">版本名</label>
            <input
              id="upload-version-label"
              v-model.trim="versionLabel"
              class="input"
              placeholder="如：Plus / 风云再起 / 大蛇版"
              maxlength="64"
            />
          </div>
        </template>

        <div v-if="quotaError || error || singleItem?.error" class="err" role="alert" data-testid="upload-error">
          {{ quotaError || error || singleItem?.error }}
        </div>

        <footer class="df">
          <button
            v-if="uploading"
            type="button"
            class="btn"
            data-testid="upload-cancel-btn"
            @click="cancelAllUploads"
          >
            取消上传
          </button>
          <button
            v-else
            type="button"
            class="btn"
            @click="$emit('close')"
          >
            {{ doneCount > 0 && hasRemainingUnfinished ? '关闭' : '取消' }}
          </button>
          <button
            type="button"
            class="btn btn-primary"
            data-testid="upload-submit-btn"
            :disabled="!canSubmit || uploading"
            @click="submit"
          >
            <span v-if="!uploading">{{ submitButtonLabel }}</span>
            <span v-else>{{ uploadingLabel }}</span>
          </button>
        </footer>
      </div>

      <div
        v-if="conflictPrompt"
        class="conflict-mask"
        data-testid="upload-conflict-dialog"
        @click.stop
      >
        <div
          ref="conflictDialogRef"
          class="conflict-card"
          role="dialog"
          aria-modal="true"
          aria-labelledby="upload-conflict-title"
        >
          <h4 id="upload-conflict-title" class="conflict-title">发现同名游戏</h4>
          <p class="conflict-desc">
            你上传的文件「<strong>{{ conflictPrompt.item.file.name }}</strong>」与库里已有的游戏
            「<strong>{{ conflictPrompt.existing?.title || conflictPrompt.item.title }}</strong>」
            （{{ conflictPrompt.existing?.isPublic ? '公开' : '私密' }}）同名。请选择处理方式：
          </p>
          <ul class="conflict-notes">
            <li><strong>覆盖为新版本</strong>：更新当前游戏文件，保留原有公开状态，旧版本的存档仍可在「我的游戏 → 我的存档」中找到。</li>
            <li><strong>另存为新游戏</strong>：保留原有游戏，作为一款独立游戏添加。</li>
            <li><strong>跳过</strong>：暂时不上传这个文件。</li>
          </ul>
          <label v-if="conflictPrompt.remainingCount > 0" class="conflict-remember">
            <input type="checkbox" v-model="conflictRememberAll" data-testid="conflict-remember-all" />
            <span>对剩余全部同名游戏这样处理（还有 {{ conflictPrompt.remainingCount }} 个待上传）</span>
          </label>
          <div class="conflict-actions">
            <button
              type="button"
              class="btn"
              data-testid="conflict-skip-btn"
              @click="resolveConflict('skip')"
            >
              跳过
            </button>
            <button
              type="button"
              class="btn"
              data-testid="conflict-rename-btn"
              @click="resolveConflict('rename')"
            >
              另存为新游戏
            </button>
            <button
              type="button"
              class="btn btn-primary"
              data-testid="conflict-overwrite-btn"
              @click="resolveConflict('overwrite')"
            >
              覆盖为新版本
            </button>
          </div>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<script setup>
import { ref, computed, onMounted, onBeforeUnmount, watch } from 'vue'
import { platforms } from '../constants/platforms.js'
import { api, defaultCodeForStatus, localizeApiError } from '../api/client.js'
import { useAuth } from '../composables/useAuth.js'
import { useSettings } from '../composables/useSettings.js'
import { useFocusTrap } from '../composables/useFocusTrap.js'
import { useToast } from '../composables/useDialog.js'
import { fmtSize } from '../utils/format.js'

const UPLOAD_TIMEOUT_MS = 120_000

// Same-hardware alias pairs that can safely preselect a default while reminding the user to confirm.
const SAME_FAMILY_GROUPS = [
  ['nes', 'famicom'],
  ['sfc', 'snes'],
  ['gb', 'gbc'],
  ['megadrive', 'genesis'],
]

const props = defineProps({
  uploadHandler: { type: Function, default: null },
})
const emit = defineEmits(['close', 'uploaded'])

const auth = useAuth() || {}
const { user, isAdmin, refresh: refreshAuth } = auth
const { settings } = useSettings()
const toast = useToast()

const dialogRef = ref(null)
const conflictDialogRef = ref(null)
const fileInput = ref(null)

let nextId = 0
let activeXhr = null
let activeAbortController = null
let cancelBatchRequested = false
let mineFetchController = null
let mineFetchEpoch = 0
let conflictResolver = null
let unmounted = false

const queue = ref([])
const isPublic = ref(false)
const isPublicTouched = ref(false)
const uploading = ref(false)
const error = ref('')
const dragging = ref(false)
const mineUsedBytes = ref(null)
const mineQuotaBytes = ref(null)

const conflictPrompt = ref(null)
const conflictRememberAll = ref(false)
let rememberedConflictPolicy = null

const isUserAdmin = computed(() => Boolean(isAdmin?.value || user?.value?.role === 'admin'))
const maxBytes = computed(() => Number(settings.value?.maxUploadBytes) || 100 * 1024 * 1024)
const canPublishDirectly = computed(() =>
  Boolean(
    isUserAdmin.value ||
    settings.value?.allowUserPublicUpload === true ||
    settings.value?.allowUserPublicUpload === '1',
  ),
)

watch(canPublishDirectly, (allowed) => {
  if (!allowed) {
    isPublic.value = false
    isPublicTouched.value = false
  }
})

useFocusTrap(dialogRef, {
  enabled: computed(() => !conflictPrompt.value),
  onEscape: () => {
    if (!uploading.value) emit('close')
  },
})

useFocusTrap(conflictDialogRef, {
  enabled: computed(() => Boolean(conflictPrompt.value)),
  onEscape: () => resolveConflict('skip'),
})

function onMaskClick() {
  if (conflictPrompt.value || uploading.value) return
  emit('close')
}

function onTogglePublic(checked) {
  isPublic.value = Boolean(checked)
  isPublicTouched.value = true
}

const usedBytes = computed(() => {
  const raw = mineUsedBytes.value ?? user?.value?.usedBytes ?? 0
  const n = Number(raw)
  return Number.isFinite(n) && n >= 0 ? n : 0
})
const quotaBytes = computed(() => {
  if (isUserAdmin.value) return 0
  const raw = mineQuotaBytes.value ?? user?.value?.quotaBytes ?? settings?.value?.defaultUserQuotaBytes ?? 0
  const n = Number(raw)
  return Number.isFinite(n) && n > 0 ? n : 0
})
const remainingQuotaBytes = computed(() => Math.max(0, quotaBytes.value - usedBytes.value))
const quotaPercent = computed(() =>
  quotaBytes.value > 0
    ? Math.min(100, Math.round((usedBytes.value / quotaBytes.value) * 100))
    : 0,
)

const isBatchMode = computed(() => queue.value.length > 1)
const singleItem = computed(() => (queue.value.length === 1 ? queue.value[0] : null))
const doneCount = computed(() => queue.value.filter((i) => i.status === 'done').length)
const skippedCount = computed(() => queue.value.filter((i) => i.status === 'skipped').length)
const failedCount = computed(() => queue.value.filter((i) => i.status === 'error').length)
const hasRemainingUnfinished = computed(() =>
  queue.value.some((i) => i.status !== 'done'),
)

function fileExt(name = '') {
  const base = String(name).replace(/\\/g, '/').split('/').pop() || ''
  const dotIdx = base.lastIndexOf('.')
  if (dotIdx <= 0 || base === '..') return ''
  return base.slice(dotIdx).toLowerCase()
}

function extBadge(name = '') {
  const ext = fileExt(name)
  if (!ext) return 'GAME'
  return ext.slice(1).toUpperCase().slice(0, 4)
}

function matchingPlatformsForExt(ext) {
  if (!ext) return []
  return Object.entries(platforms).filter(([, p]) => p.fileExtensions.includes(ext))
}

function isSameFamilyGroup(ids) {
  if (ids.length <= 1) return false
  return SAME_FAMILY_GROUPS.some((group) => ids.every((id) => group.includes(id)))
}

function analyzeFilePlatform(name) {
  const ext = fileExt(name)
  const matches = matchingPlatformsForExt(ext)
  if (matches.length === 0) {
    return { ext, platform: '', candidates: [], ambiguous: false, unsupported: true }
  }
  if (matches.length === 1) {
    return { ext, platform: matches[0][0], candidates: matches, ambiguous: false, unsupported: false }
  }
  const ids = matches.map(([id]) => id)
  if (isSameFamilyGroup(ids)) {
    return { ext, platform: ids[0], candidates: matches, ambiguous: true, unsupported: false }
  }
  // Cross-family shared extensions (e.g. .zip, .bin): never silently guess.
  return { ext, platform: '', candidates: matches, ambiguous: true, unsupported: false }
}

function isExtensionAllowedForPlatform(platformId, name) {
  const p = platforms[platformId]
  if (!p) return false
  const ext = fileExt(name)
  return Boolean(ext && p.fileExtensions.includes(ext))
}

function isUnrecoverable(item) {
  return item?.errorKind === 'size' || item?.errorKind === 'empty' || item?.errorKind === 'format'
}

function canRetrySingleItem(item) {
  if (!item || item.status === 'done' || item.status === 'uploading') return false
  if (isUnrecoverable(item)) return false
  if (!item.platform || item.errorKind === 'platform-mismatch') return false
  return item.status === 'error' || item.status === 'skipped'
}

const actionableItems = computed(() =>
  queue.value.filter(
    (item) =>
      item.status !== 'done' &&
      item.status !== 'skipped' &&
      !isUnrecoverable(item) &&
      item.file.size > 0 &&
      item.file.size <= maxBytes.value &&
      Boolean(item.platform) &&
      isExtensionAllowedForPlatform(item.platform, item.file.name),
  ),
)

// Compute per-item quota allocation so valid smaller items are not blocked by a later overflowing item.
const itemQuotaMap = computed(() => {
  const map = new Map()
  if (isUserAdmin.value || quotaBytes.value <= 0) return map
  let remaining = remainingQuotaBytes.value
  for (const item of actionableItems.value) {
    const size = Number(item.file?.size) || 0
    if (size <= remaining) {
      map.set(item.id, { over: false, remainingBefore: remaining })
      remaining -= size
    } else {
      map.set(item.id, { over: true, remainingBefore: remaining })
    }
  }
  return map
})

const fittingItems = computed(() =>
  actionableItems.value.filter((item) => !itemQuotaMap.value.get(item.id)?.over),
)

const totalActionableBytes = computed(() =>
  actionableItems.value.reduce((sum, item) => sum + (Number(item.file?.size) || 0), 0),
)

const queuedBytes = computed(() =>
  fittingItems.value.reduce((sum, item) => sum + (Number(item.file?.size) || 0), 0),
)

const hasQuotaOverflowItem = computed(() =>
  !isUserAdmin.value &&
  quotaBytes.value > 0 &&
  actionableItems.value.some((item) => itemQuotaMap.value.get(item.id)?.over),
)

const isOverQuota = computed(() =>
  !isUserAdmin.value &&
  quotaBytes.value > 0 &&
  actionableItems.value.length > 0 &&
  fittingItems.value.length === 0,
)

const quotaError = computed(() => {
  if (!hasQuotaOverflowItem.value) return ''
  if (fittingItems.value.length === 0) {
    return `超出剩余存储配额（剩余 ${fmtSize(remainingQuotaBytes.value)}，待上传 ${fmtSize(totalActionableBytes.value)}）`
  }
  const overCount = actionableItems.value.length - fittingItems.value.length
  return `有 ${overCount} 个文件超出剩余存储配额（剩余 ${fmtSize(remainingQuotaBytes.value)}，合计 ${fmtSize(totalActionableBytes.value)}），已标出超出项`
})

const canSubmit = computed(() => fittingItems.value.length > 0 && !isOverQuota.value)

const submitButtonLabel = computed(() => {
  if (isBatchMode.value) {
    const count = fittingItems.value.length
    if (hasQuotaOverflowItem.value && count > 0) {
      return `上传可容纳项 (${count})`
    }
    if (failedCount.value > 0 && doneCount.value > 0) {
      return `重试失败项 (${count})`
    }
    return `批量上传 (${count})`
  }
  if (singleItem.value?.status === 'error' && canRetrySingleItem(singleItem.value)) {
    return '重试上传'
  }
  return '上传'
})

const uploadingLabel = computed(() => {
  const active = queue.value.find((i) => i.status === 'uploading')
  if (!isBatchMode.value) return `${active?.progress ?? 0}%`
  return `上传中 ${doneCount.value + 1}/${queue.value.length} (${active?.progress ?? 0}%)`
})

const asVariant = ref(false)
const parentRomId = ref(null)
const versionLabel = ref('')
const existingRoms = ref([])
const parentQuery = ref('')

async function loadMineMeta() {
  if (mineFetchController) mineFetchController.abort()
  const controller = new AbortController()
  mineFetchController = controller
  const epoch = ++mineFetchEpoch
  try {
    const res = await api.romsMine({ limit: 100 }, { signal: controller.signal })
    if (epoch !== mineFetchEpoch || unmounted) return
    existingRoms.value = (res?.roms || []).filter((r) => !r.parentRomId)
    if (res?.usedBytes !== undefined && res?.usedBytes !== null) {
      mineUsedBytes.value = Number(res.usedBytes)
    }
    if (res?.quotaBytes !== undefined && res?.quotaBytes !== null) {
      mineQuotaBytes.value = Number(res.quotaBytes)
    }
  } catch (err) {
    if (err?.aborted || epoch !== mineFetchEpoch || unmounted) return
    existingRoms.value = []
  }
}

onMounted(() => {
  loadMineMeta()
})

onBeforeUnmount(() => {
  unmounted = true
  if (mineFetchController) mineFetchController.abort()
  if (activeXhr) {
    try { activeXhr.abort() } catch {}
    activeXhr = null
  }
  if (activeAbortController) {
    activeAbortController.abort()
    activeAbortController = null
  }
  if (conflictResolver) {
    const r = conflictResolver
    conflictResolver = null
    r('skip')
  }
})

const PLATFORM_FILTER_LABELS = {
  arcade: '街机',
  nes: '红白机 (NES)',
  famicom: '红白机 (FC)',
  fds: '任天堂磁碟机',
  sfc: '超任 (SFC)',
  snes: '超任 (SNES)',
  gb: 'Game Boy',
  gbc: 'Game Boy Color',
  gba: 'GBA',
  megadrive: '世嘉 MD',
  genesis: '世嘉 GEN',
  sms: '世嘉 SMS',
  gamegear: '世嘉 GG',
  psx: '索尼 PS1',
}

function platformFilterLabel(id) {
  return PLATFORM_FILTER_LABELS[id] || platforms[id]?.displayName || id
}

const platformList = computed(() => Object.entries(platforms))

const sameCandidates = computed(() => {
  const plat = singleItem.value?.platform
  if (!plat) return []
  return existingRoms.value.filter((r) => r.platform === plat)
})

const filteredParents = computed(() => {
  const q = parentQuery.value.trim().toLowerCase()
  if (!q) return sameCandidates.value
  return sameCandidates.value.filter((r) =>
    r.title.toLowerCase().includes(q) || (r.fileName || '').toLowerCase().includes(q),
  )
})

watch(asVariant, (on) => {
  if (!on) { parentRomId.value = null; versionLabel.value = ''; parentQuery.value = '' }
})
watch(isBatchMode, (batch) => {
  if (batch) asVariant.value = false
})
watch(() => singleItem.value?.platform, () => { parentRomId.value = null; parentQuery.value = '' })

function ambiguousHint(item) {
  if (item?.candidates?.length > 1) {
    const labels = item.candidates.slice(0, 3).map(([, p]) => p.shortLabel).join(' / ')
    return item.candidates.length > 3
      ? `请确认平台（支持 ${labels} 等）`
      : `请确认平台（${labels}）`
  }
  return '请选择平台'
}

function siblingHint(item) {
  const others = (item?.candidates || [])
    .filter(([id]) => id !== item.platform)
    .map(([, p]) => p.shortLabel)
  if (others.length > 0) return `已预选，请确认（也可能是 ${others.join('/')}）`
  return ''
}

function openFilePicker() {
  if (uploading.value) return
  fileInput.value?.click?.()
}

function onDropZoneClick() {
  if (queue.value.length === 0 && !uploading.value) {
    openFilePicker()
  }
}

function onDropZoneKey() {
  if (queue.value.length === 0 && !uploading.value) {
    openFilePicker()
  }
}

function selectSinglePlatform(id) {
  const item = singleItem.value
  if (!item || uploading.value || isUnrecoverable(item)) return
  item.platform = id
  item.platformConfirmed = true
  revalidateItemPlatform(item)
}

function onItemPlatformChange(item) {
  item.platformConfirmed = true
  revalidateItemPlatform(item)
}

function revalidateItemPlatform(item) {
  if (isUnrecoverable(item)) return
  if (!item.platform) {
    if (item.errorKind === 'platform-mismatch') {
      item.status = 'pending'
      item.error = ''
      item.errorKind = ''
    }
    return
  }
  if (!isExtensionAllowedForPlatform(item.platform, item.file.name)) {
    const ext = fileExt(item.file.name) || '无扩展名'
    item.status = 'error'
    item.error = `${platforms[item.platform]?.shortLabel || '当前平台'} 不支持 ${ext} 格式`
    item.errorKind = 'platform-mismatch'
  } else if (item.errorKind === 'platform-mismatch') {
    item.status = 'pending'
    item.error = ''
    item.errorKind = ''
  }
}

function enqueueFiles(fileList) {
  const incoming = Array.from(fileList || []).filter(Boolean)
  if (incoming.length === 0) return
  error.value = ''

  for (const f of incoming) {
    const analysis = analyzeFilePlatform(f.name)
    let status = 'pending'
    let itemErr = ''
    let errorKind = ''

    if (f.size === 0) {
      status = 'error'
      itemErr = '文件为空（0 字节）'
      errorKind = 'empty'
    } else if (f.size > maxBytes.value) {
      status = 'error'
      itemErr = `文件超过单文件上限 ${fmtSize(maxBytes.value)}`
      errorKind = 'size'
    } else if (analysis.unsupported) {
      status = 'error'
      itemErr = analysis.ext
        ? `不支持的文件格式（${analysis.ext}）`
        : '文件缺少有效扩展名'
      errorKind = 'format'
    }

    queue.value.push({
      id: ++nextId,
      file: f,
      title: f.name.replace(/\.[^.]+$/, ''),
      titleDirty: false,
      platform: errorKind ? '' : analysis.platform,
      candidates: analysis.candidates,
      platformAmbiguous: analysis.ambiguous,
      platformConfirmed: false,
      status,
      progress: 0,
      error: itemErr,
      errorKind,
    })
  }
}

function onFile(e) {
  enqueueFiles(e.target.files)
  if (e.target) e.target.value = ''
}

function onDrop(e) {
  dragging.value = false
  if (uploading.value) return
  enqueueFiles(e.dataTransfer?.files)
}

function removeItem(id) {
  if (uploading.value) return
  queue.value = queue.value.filter((item) => item.id !== id)
  if (queue.value.length > 0 && queue.value.every((i) => i.status === 'done')) {
    error.value = ''
    emit('close')
    return
  }
  if (failedCount.value === 0) {
    error.value = ''
  }
}

function clearQueue() {
  if (uploading.value) return
  queue.value = []
  error.value = ''
  rememberedConflictPolicy = null
}

function onApplyBatchPlatform(e) {
  const nextPlat = e.target.value
  e.target.value = ''
  if (!nextPlat) return
  let applied = 0
  let skippedMismatch = 0
  for (const item of queue.value) {
    if (item.status === 'done' || isUnrecoverable(item)) continue
    if (isExtensionAllowedForPlatform(nextPlat, item.file.name)) {
      item.platform = nextPlat
      item.platformConfirmed = true
      if (item.errorKind === 'platform-mismatch') {
        item.status = 'pending'
        item.error = ''
        item.errorKind = ''
      }
      applied += 1
    } else {
      skippedMismatch += 1
    }
  }
  if (skippedMismatch > 0) {
    toast.info(`已套用 ${applied} 个，跳过 ${skippedMismatch} 个不支持该平台格式的文件`)
  }
}

function createUploadError({ status = 0, code, data = null, message, aborted = false } = {}) {
  const resolvedCode = code || (status > 0 ? defaultCodeForStatus(status) : 'request_failed')
  const err = new Error(message || localizeApiError(status, data?.error, resolvedCode))
  err.status = status
  err.code = resolvedCode
  err.data = data
  if (aborted) err.aborted = true
  return err
}

function sendViaXhr(fd, onProgress, signal) {
  if (typeof props.uploadHandler === 'function') {
    return props.uploadHandler(fd, onProgress, { signal })
  }
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest()
    activeXhr = xhr
    xhr.open('POST', '/api/roms/upload')
    xhr.withCredentials = true
    xhr.timeout = UPLOAD_TIMEOUT_MS

    const onAbortSignal = () => {
      try { xhr.abort() } catch {}
    }
    if (signal) {
      if (signal.aborted) {
        activeXhr = null
        reject(createUploadError({ status: 0, code: 'aborted', message: '已取消上传', aborted: true }))
        return
      }
      signal.addEventListener('abort', onAbortSignal, { once: true })
    }

    const cleanup = () => {
      if (activeXhr === xhr) activeXhr = null
      if (signal) signal.removeEventListener('abort', onAbortSignal)
    }

    xhr.upload.onprogress = (e) => {
      if (e.lengthComputable) onProgress(Math.round((e.loaded / e.total) * 100))
    }
    xhr.onload = () => {
      cleanup()
      let data = null
      try {
        if (xhr.responseText) data = JSON.parse(xhr.responseText)
      } catch {
        data = null
      }
      if (xhr.status >= 200 && xhr.status < 300) {
        resolve(data)
        return
      }
      const code = data?.code || defaultCodeForStatus(xhr.status)
      const err = createUploadError({
        status: xhr.status,
        code,
        data,
        message: localizeApiError(xhr.status, data?.error, code),
      })
      if (xhr.status === 401 && code !== 'guest_play_disabled') {
        try {
          window.dispatchEvent(new CustomEvent('pa:auth-expired', {
            detail: { path: '/api/roms/upload', method: 'POST', isWrite: true, error: err },
          }))
        } catch {}
      }
      reject(err)
    }
    xhr.onerror = () => {
      cleanup()
      reject(createUploadError({ status: 0, code: 'network_error', message: '网络连接失败，请检查网络后重试' }))
    }
    xhr.ontimeout = () => {
      cleanup()
      reject(createUploadError({ status: 0, code: 'timeout', message: '上传超时，请检查网络后重试' }))
    }
    xhr.onabort = () => {
      cleanup()
      reject(createUploadError({ status: 0, code: 'aborted', message: '已取消上传', aborted: true }))
    }
    xhr.send(fd)
  })
}

function buildFormData(item, onConflict, batch) {
  const fd = new FormData()
  // CONTRACT §3: onConflict MUST be appended before file.
  fd.append('onConflict', onConflict)
  fd.append('platform', item.platform)
  if (onConflict !== 'overwrite' || item.titleDirty) {
    fd.append('title', item.title || item.file.name)
  }
  if (onConflict !== 'overwrite' || isPublicTouched.value) {
    fd.append('isPublic', String(isPublic.value))
  }
  if (!batch && asVariant.value && parentRomId.value) {
    fd.append('parentRomId', String(parentRomId.value))
    fd.append('versionLabel', versionLabel.value || '其他版本')
  }
  fd.append('file', item.file)
  return fd
}

function askConflictDecision(item, existing, remainingCount) {
  return new Promise((resolve) => {
    conflictRememberAll.value = false
    conflictPrompt.value = { item, existing, remainingCount }
    conflictResolver = resolve
  })
}

function resolveConflict(choice) {
  const remember = conflictRememberAll.value
  conflictPrompt.value = null
  if (remember && (choice === 'overwrite' || choice === 'rename' || choice === 'skip')) {
    rememberedConflictPolicy = choice
  }
  if (conflictResolver) {
    const r = conflictResolver
    conflictResolver = null
    r(choice)
  }
}

function cancelCurrentItem() {
  if (activeAbortController) {
    activeAbortController.abort()
  }
  if (activeXhr) {
    try { activeXhr.abort() } catch {}
  }
}

function cancelAllUploads() {
  cancelBatchRequested = true
  cancelCurrentItem()
}

function friendlyUploadError(err) {
  if (err?.aborted || err?.code === 'aborted') return '已取消上传'
  if (err?.code === 'timeout') return '上传超时，请检查网络后重试'
  if (err?.code === 'network_error') return '网络连接失败，请检查网络后重试'
  if (err?.code === 'rate_limited') return '上传太频繁，请稍后再试'
  if (err?.code === 'payload_too_large') return err?.message || '文件超过大小或剩余存储空间限制'
  if (err?.code === 'forbidden') return err?.message || '无权执行该操作'
  return err?.message || '上传失败，请重试'
}

async function uploadSingleItem(item, { batch, remainingCount }) {
  item.status = 'uploading'
  item.progress = 0
  item.error = ''
  item.errorKind = ''

  let policy = rememberedConflictPolicy || 'ask'

  while (true) {
    if (cancelBatchRequested || unmounted) {
      item.status = 'error'
      item.error = '已取消上传'
      item.errorKind = 'cancelled'
      return { uploaded: false, cancelled: true }
    }

    const controller = new AbortController()
    activeAbortController = controller
    const fd = buildFormData(item, policy, batch)

    try {
      const data = await sendViaXhr(fd, (pct) => {
        item.progress = pct
      }, controller.signal)
      item.status = 'done'
      item.progress = 100
      item.error = ''
      item.errorKind = ''
      if (batch) {
        emit('uploaded', data, { keepOpen: true })
      } else {
        emit('uploaded', data)
      }
      return { uploaded: true, cancelled: false }
    } catch (err) {
      if (activeAbortController === controller) activeAbortController = null

      if (err?.status === 409 && err?.code === 'rom_exists' && policy === 'ask') {
        let decision = rememberedConflictPolicy
        if (!decision) {
          decision = await askConflictDecision(item, err?.data?.existing || null, remainingCount)
        }
        if (decision === 'skip') {
          item.status = 'skipped'
          item.progress = 0
          item.error = '已跳过（存在同名游戏）'
          item.errorKind = 'skipped'
          return { uploaded: false, cancelled: false }
        }
        policy = decision
        item.status = 'uploading'
        item.progress = 0
        continue
      }

      if (err?.aborted || err?.code === 'aborted') {
        item.status = 'error'
        item.error = '已取消上传'
        item.errorKind = 'cancelled'
        return { uploaded: false, cancelled: true }
      }

      item.status = 'error'
      item.error = friendlyUploadError(err)
      item.errorKind = err?.code || 'upload-error'
      if (!batch) error.value = item.error
      return { uploaded: false, cancelled: false }
    } finally {
      if (activeAbortController === controller) activeAbortController = null
    }
  }
}

function buildBatchSummaryMessage() {
  const retryable = queue.value.filter((i) => i.status === 'error' && !isUnrecoverable(i) && i.errorKind !== 'platform-mismatch').length
  const needPlat = queue.value.filter((i) => i.status !== 'done' && !isUnrecoverable(i) && (!i.platform || i.errorKind === 'platform-mismatch')).length
  const invalid = queue.value.filter((i) => isUnrecoverable(i)).length
  const skipped = skippedCount.value
  const parts = []
  if (doneCount.value > 0) parts.push(`已完成 ${doneCount.value} 个`)
  if (retryable > 0) parts.push(`${retryable} 个上传失败（可单独重试）`)
  if (needPlat > 0) parts.push(`${needPlat} 个需先选择或调整平台`)
  if (invalid > 0) parts.push(`${invalid} 个文件超限或格式无效`)
  if (skipped > 0) parts.push(`${skipped} 个已跳过`)
  return parts.join('，')
}

async function runUploadTargets(targets) {
  if (!targets.length || uploading.value) return
  uploading.value = true
  cancelBatchRequested = false
  error.value = ''
  const batch = isBatchMode.value
  let uploadedAny = false

  try {
    for (let idx = 0; idx < targets.length; idx += 1) {
      if (cancelBatchRequested || unmounted) break
      const item = targets[idx]
      const remainingCount = targets.length - idx - 1
      const result = await uploadSingleItem(item, { batch, remainingCount })
      if (result.uploaded) uploadedAny = true
      if (cancelBatchRequested) break
    }

    if (uploadedAny && !unmounted) {
      await Promise.allSettled([refreshAuth?.(), loadMineMeta()])
    }

    if (batch && !unmounted) {
      const remainingUnfinished = queue.value.filter((i) => i.status !== 'done').length
      if (remainingUnfinished === 0) {
        emit('close')
      } else {
        error.value = buildBatchSummaryMessage()
      }
    }
  } finally {
    uploading.value = false
    cancelBatchRequested = false
    activeXhr = null
    activeAbortController = null
  }
}

async function submit() {
  if (isOverQuota.value) {
    error.value = quotaError.value || '超出剩余存储配额'
    return
  }
  rememberedConflictPolicy = null
  await runUploadTargets([...fittingItems.value])
}

async function retrySingleItem(item) {
  if (!canRetrySingleItem(item) || uploading.value) return
  if (!isUserAdmin.value && quotaBytes.value > 0 && item.file.size > remainingQuotaBytes.value) {
    item.status = 'error'
    item.error = `超出剩余存储配额（剩余 ${fmtSize(remainingQuotaBytes.value)}，需 ${fmtSize(item.file.size)}）`
    return
  }
  // Reset remembered skip policy when the user explicitly retries a skipped item.
  if (item.status === 'skipped') rememberedConflictPolicy = null
  await runUploadTargets([item])
}
</script>

<style scoped>
.sr-only {
  position: absolute;
  width: 1px;
  height: 1px;
  padding: 0;
  margin: -1px;
  overflow: hidden;
  clip: rect(0, 0, 0, 0);
  white-space: nowrap;
  border: 0;
}

.mask {
  position: fixed;
  inset: 0;
  background: rgba(15, 23, 42, 0.44);
  backdrop-filter: blur(6px);
  -webkit-backdrop-filter: blur(6px);
  z-index: 300;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 20px;
  animation: fadeIn 0.2s var(--ease-out);
}
@keyframes fadeIn { from { opacity: 0; } to { opacity: 1; } }

.dialog {
  width: 100%;
  max-width: 580px;
  max-height: 90dvh;
  overflow-y: auto;
  overscroll-behavior: contain;
  border-radius: var(--r-lg);
  padding: 24px 26px;
  background: var(--bg-1);
  border: 1px solid var(--border);
  box-shadow: var(--shadow-lg);
  animation: popIn 0.2s var(--ease-spring);
}
@keyframes popIn { from { opacity: 0; transform: scale(0.96); } to { opacity: 1; transform: scale(1); } }

.dh { display: flex; align-items: center; justify-content: space-between; gap: 8px; margin-bottom: 16px; }
.dh h3 { margin: 0; font-size: 18px; font-weight: 600; color: var(--text-primary); }
.dh-count { font-size: 13px; font-weight: 500; color: var(--text-secondary); margin-left: 4px; }

.quota-card {
  margin-bottom: 14px;
  padding: 10px 14px;
  border-radius: var(--r-md);
  background: var(--bg-2);
  border: 1px solid var(--border);
}
.quota-card.is-warn {
  border-color: color-mix(in srgb, var(--warn) 45%, var(--border));
}
.quota-card.is-over {
  border-color: color-mix(in srgb, var(--error) 45%, var(--border));
  background: color-mix(in srgb, var(--error) 8%, var(--bg-2));
}
.quota-meta {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 6px 10px;
  font-size: 12px;
  color: var(--text-secondary);
  margin-bottom: 7px;
}
.quota-card.is-over .quota-meta { color: var(--error-text); font-weight: 600; }
.quota-track {
  height: 6px;
  border-radius: var(--r-pill);
  background: var(--bg-3);
  overflow: hidden;
}
.quota-fill {
  height: 100%;
  border-radius: var(--r-pill);
  background: var(--accent-btn);
  transition: width var(--t) var(--ease-out), background var(--t-fast);
}
.quota-card.is-warn .quota-fill { background: var(--warn); }
.quota-card.is-over .quota-fill { background: var(--error-btn); }
.quota-sub {
  margin-top: 6px;
  font-size: 12px;
  color: var(--text-secondary);
}

.drop {
  position: relative;
  border: 2px dashed var(--border-strong);
  border-radius: var(--r-md);
  padding: 26px 20px;
  text-align: center;
  cursor: pointer;
  color: var(--text-secondary);
  transition: all var(--t) var(--ease-out);
  background: var(--bg-2);
}
.drop:hover, .drop:focus-visible { border-color: var(--accent); outline: none; box-shadow: var(--shadow-focus); }
.drop.dragging { border-color: var(--accent); background: var(--accent-soft); color: var(--text-primary); }
.drop.has-file { padding: 12px; border-style: solid; border-color: var(--border); cursor: default; background: var(--bg-1); box-shadow: none; }

.drop-icon {
  width: 52px;
  height: 52px;
  margin: 0 auto 10px;
  border-radius: var(--r-md);
  background: var(--accent-btn);
  color: var(--avatar-text, #FFFFFF);
  display: flex;
  align-items: center;
  justify-content: center;
}
.drop-title { margin: 8px 0 4px; font-weight: 600; font-size: 14px; color: var(--text-primary); }
.drop-sub { margin: 0; font-size: 12px; color: var(--text-secondary); }

.file-row { display: flex; align-items: center; gap: 10px; text-align: left; }
.file-row-actions { display: flex; align-items: center; gap: 6px; flex-shrink: 0; }
.file-icon {
  flex-shrink: 0;
  width: 42px;
  height: 42px;
  border-radius: var(--r-sm);
  background: var(--accent-soft);
  color: var(--accent);
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 11px;
  font-weight: 700;
  letter-spacing: 0.03em;
}
.file-meta { flex: 1; min-width: 0; }
.fn { font-size: 14px; font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--text-primary); }
.fs { font-size: 12px; color: var(--text-secondary); margin-top: 2px; }
.inline-status.uploading { color: var(--accent); font-weight: 600; }
.inline-status.done { color: var(--success-text); font-weight: 600; }
.inline-status.warn { color: var(--warn-text); font-weight: 600; }

.item-progress {
  margin-top: 6px;
  height: 4px;
  border-radius: var(--r-pill);
  background: var(--bg-3);
  overflow: hidden;
}
.item-progress-fill {
  height: 100%;
  background: var(--accent-btn);
  transition: width 0.12s linear;
}

.batch-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding-bottom: 10px;
  margin-bottom: 10px;
  border-bottom: 1px solid var(--border);
  flex-wrap: wrap;
}
.batch-stat {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-secondary);
}
.batch-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.batch-plat-select {
  height: 32px;
  max-width: 100%;
  min-width: 0;
  padding: 0 8px;
  border-radius: var(--r-sm);
  border: 1px solid var(--border-strong);
  background: var(--bg-2);
  color: var(--text-primary);
  font-size: 12px;
  font-family: inherit;
}

.queue-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
  max-height: 290px;
  overflow-y: auto;
  text-align: left;
}
.q-row {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  padding: 10px;
  border-radius: var(--r-md);
  border: 1px solid var(--border);
  background: var(--bg-2);
}
.q-row.st-done {
  border-color: color-mix(in srgb, var(--success) 45%, var(--border));
  background: color-mix(in srgb, var(--success) 6%, var(--bg-2));
}
.q-row.st-error, .q-row.st-quota-over {
  border-color: color-mix(in srgb, var(--error) 45%, var(--border));
}
.q-row.st-skipped {
  border-color: color-mix(in srgb, var(--warn) 45%, var(--border));
}
.q-icon { width: 36px; height: 36px; font-size: 11px; }
.q-main { flex: 1; min-width: 0; }
.q-inputs {
  display: flex;
  gap: 6px;
}
.q-title {
  flex: 1;
  min-width: 0;
  height: 32px;
  padding: 0 8px;
  border-radius: var(--r-sm);
  border: 1px solid var(--border-strong);
  background: var(--bg-1);
  color: var(--text-primary);
  font-size: 13px;
  font-family: inherit;
}
.q-plat {
  width: 108px;
  flex-shrink: 0;
  height: 32px;
  padding: 0 6px;
  border-radius: var(--r-sm);
  border: 1px solid var(--border-strong);
  background: var(--bg-1);
  color: var(--text-primary);
  font-size: 12px;
  font-family: inherit;
}
.q-plat.needs-plat {
  border-color: var(--warn);
}
.q-sub {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 4px 8px;
  margin-top: 5px;
  font-size: 12px;
  color: var(--text-secondary);
}
.q-file-meta {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  word-break: break-all;
}
.q-actions {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}
.q-badge { font-weight: 600; }
.q-badge.uploading { color: var(--accent); }
.q-badge.done { color: var(--success-text); }
.q-badge.err-text { color: var(--error-text); }
.q-badge.warn-text { color: var(--warn-text); }

.field { margin-top: 18px; }
.label-row {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 6px;
  margin-bottom: 6px;
}
.label-row .label { margin-bottom: 0; }
.label-hint { font-size: 12px; font-weight: 500; }
.warn-text { color: var(--warn-text); }

.plat-grid {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 6px;
  max-height: 220px;
  overflow-y: auto;
  padding: 2px;
}
.plat-btn {
  --pc: var(--accent);
  display: flex;
  align-items: center;
  gap: 6px;
  min-height: 36px;
  padding: 0 10px;
  border: 1px solid var(--border);
  background: var(--bg-1);
  color: var(--text-primary);
  border-radius: var(--r-md);
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  transition: all var(--t-fast);
  font-family: inherit;
  min-width: 0;
}
.plat-btn:hover:not(:disabled) { background: var(--bg-3); }
.plat-btn:focus-visible { outline: none; box-shadow: var(--shadow-focus); }
.plat-btn.active {
  background: var(--accent-btn);
  border-color: var(--accent-btn);
  color: var(--avatar-text, #FFFFFF);
  font-weight: 600;
}
.plat-btn:disabled { opacity: 0.55; cursor: not-allowed; }
.pd { width: 7px; height: 7px; border-radius: 50%; background: var(--pc); flex-shrink: 0; }
.plat-btn.active .pd { background: currentColor; }

.pub-row {
  display: flex;
  gap: 14px;
  align-items: center;
  margin-top: 14px;
  padding: 13px 15px;
  border-radius: var(--r-md);
  background: var(--bg-2);
  border: 1px solid var(--border);
  cursor: pointer;
  transition: background var(--t-fast);
}
.pub-row:hover { background: var(--bg-3); }
.pub-row.disabled { opacity: 0.72; cursor: not-allowed; }
.pub-row.disabled .sw input { cursor: not-allowed; }
.sw { position: relative; flex-shrink: 0; }
.sw input { opacity: 0; position: absolute; width: 100%; height: 100%; top: 0; left: 0; margin: 0; cursor: pointer; }
.sw input:focus-visible + .track { box-shadow: var(--shadow-focus); }
.track {
  position: relative;
  display: block;
  width: 40px;
  height: 24px;
  border-radius: 12px;
  background: var(--bg-3);
  border: 1px solid var(--border-strong);
  transition: all var(--t);
}
.thumb {
  position: absolute;
  top: 2px;
  left: 2px;
  width: 18px;
  height: 18px;
  background: #fff;
  border-radius: 50%;
  box-shadow: var(--shadow-xs);
  transition: all var(--t) var(--ease-spring);
}
.sw input:checked + .track { background: var(--success-text); border-color: var(--success-text); }
.sw input:checked + .track .thumb { transform: translateX(16px); background: var(--avatar-text, #FFFFFF); }
.pr-t { font-size: 14px; font-weight: 600; color: var(--text-primary); }
.pr-s { font-size: 12px; color: var(--text-secondary); margin-top: 3px; }

.variant-field { display: flex; flex-direction: column; gap: 8px; }
.parent-list {
  margin-top: 4px;
  max-height: 200px;
  overflow-y: auto;
  border: 1px solid var(--border);
  border-radius: var(--r-md);
  background: var(--bg-2);
}
.parent-row {
  width: 100%;
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 10px;
  padding: 10px 14px;
  border: none;
  background: transparent;
  color: var(--text-primary);
  font-family: inherit;
  font-size: 13px;
  text-align: left;
  cursor: pointer;
  border-bottom: 1px solid var(--border);
  transition: background var(--t-fast);
}
.parent-row:last-child { border-bottom: none; }
.parent-row:hover { background: var(--bg-3); }
.parent-row.selected { background: var(--accent-soft); color: var(--accent); }
.parent-title { font-weight: 500; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.parent-file { color: var(--text-secondary); font-size: 12px; flex-shrink: 0; max-width: 50%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.parent-empty { padding: 12px; font-size: 12px; color: var(--text-secondary); text-align: center; border: 1px solid var(--border); border-radius: var(--r-md); background: var(--bg-2); }

.err {
  margin-top: 14px;
  padding: 10px 14px;
  border-radius: var(--r-md);
  background: color-mix(in srgb, var(--error) 10%, transparent);
  border: 1px solid color-mix(in srgb, var(--error) 35%, transparent);
  color: var(--error-text);
  font-size: 13px;
  line-height: 1.5;
}

.df { display: flex; gap: 10px; justify-content: flex-end; flex-wrap: wrap; margin-top: 20px; }

/* Conflict nested modal */
.conflict-mask {
  position: fixed;
  inset: 0;
  z-index: 320;
  background: rgba(15, 23, 42, 0.56);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 16px;
}
.conflict-card {
  width: 100%;
  max-width: 460px;
  max-height: 90dvh;
  overflow-y: auto;
  background: var(--bg-1);
  border: 1px solid var(--border);
  border-radius: var(--r-lg);
  padding: 20px 22px;
  box-shadow: var(--shadow-lg);
}
.conflict-title { margin: 0 0 10px; font-size: 17px; font-weight: 600; color: var(--text-primary); }
.conflict-desc { margin: 0 0 10px; font-size: 14px; line-height: 1.55; color: var(--text-primary); word-break: break-word; }
.conflict-notes {
  margin: 0 0 14px;
  padding-left: 18px;
  font-size: 13px;
  line-height: 1.6;
  color: var(--text-secondary);
}
.conflict-remember {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 16px;
  font-size: 13px;
  color: var(--text-primary);
  cursor: pointer;
}
.conflict-remember input { width: 18px; height: 18px; accent-color: var(--accent-btn); }
.conflict-actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  flex-wrap: wrap;
}

@media (max-width: 560px) {
  .mask { padding: 10px; }
  .dialog { padding: 18px 16px; max-height: 92dvh; }
  .file-row { flex-wrap: wrap; }
  .file-meta { flex: 1 1 calc(100% - 56px); }
  .file-row-actions { width: 100%; justify-content: flex-end; }
  .batch-actions { width: 100%; }
  .batch-plat-select { flex: 1 1 150px; width: 100%; }
  .q-row { flex-wrap: wrap; }
  .q-main { flex: 1 1 calc(100% - 48px); }
  .q-inputs { flex-direction: column; }
  .q-plat { width: 100%; }
  .q-actions { width: 100%; justify-content: flex-end; }
  .plat-grid { grid-template-columns: repeat(auto-fill, minmax(84px, 1fr)); }
  .conflict-actions { flex-direction: column-reverse; }
  .conflict-actions .btn { width: 100%; justify-content: center; }
}

@media (max-width: 820px), (pointer: coarse) {
  .dialog .btn,
  .dialog .close-btn,
  .plat-btn,
  .batch-plat-select,
  .q-title,
  .q-plat,
  .parent-row,
  .conflict-actions .btn {
    min-height: 44px;
  }
  .dialog .btn-icon {
    min-width: 44px;
  }
  .conflict-remember {
    min-height: 44px;
  }
}
</style>
