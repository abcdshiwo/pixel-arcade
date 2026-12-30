<template>
  <Teleport to="body">
    <div class="mask" @click.self="emit('close')">
      <div
        ref="dialogRef"
        class="dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="version-picker-title"
      >
        <header class="dh">
          <div class="dh-text">
            <h3 id="version-picker-title">选择版本</h3>
            <p class="sub">
              {{ displayTitle }}
              <template v-if="!loading && !loadError"> · {{ versions.length }} 个版本</template>
            </p>
          </div>
          <button
            type="button"
            class="close-btn"
            aria-label="关闭"
            @click="emit('close')"
          >
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" aria-hidden="true">
              <path d="M18 6 6 18M6 6l12 12" />
            </svg>
          </button>
        </header>

        <div v-if="loading" class="loading" aria-label="正在加载版本列表" aria-busy="true">
          <div class="skeleton row-skeleton"></div>
          <div class="skeleton row-skeleton"></div>
        </div>

        <div v-else-if="loadError" class="state-box" role="alert">
          <p class="state-text">{{ loadError }}</p>
          <button type="button" class="btn btn-sm retry-btn" @click="loadVersions">重试</button>
        </div>

        <div v-else-if="!versions.length" class="state-box" role="status">
          <p class="state-text">暂无可选版本</p>
        </div>

        <div v-else class="list">
          <button
            v-for="(v, i) in versions"
            :key="v.id"
            type="button"
            class="row"
            @click="emit('pick', v)"
          >
            <span class="row-idx">{{ i + 1 }}</span>
            <div class="left">
              <div class="name">{{ versionName(v) }}</div>
              <div v-if="v.coreName" class="meta">{{ v.coreName }}</div>
            </div>
            <svg class="chev" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" aria-hidden="true">
              <polyline points="9 18 15 12 9 6" />
            </svg>
          </button>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<script setup>
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { api } from '../api/client.js'
import { useFocusTrap } from '../composables/useFocusTrap.js'
import { getArcadeTitle } from '../utils/arcadeTitles.js'

const props = defineProps({
  rom: { type: Object, required: true },
})
const emit = defineEmits(['close', 'pick'])

const dialogRef = ref(null)
const versions = ref([])
const loading = ref(true)
const loadError = ref('')
let fetchSeq = 0
let abortController = null

useFocusTrap(dialogRef, {
  onEscape: () => emit('close'),
})

const displayTitle = computed(() => getArcadeTitle(props.rom).titleZh)

function formatVersionsError(err) {
  switch (err?.code) {
    case 'network_error':
      return '网络连接失败，无法读取版本列表'
    case 'timeout':
      return '读取版本列表超时，请重试'
    case 'unauthorized':
    case 'guest_play_disabled':
      return '请先登录后查看版本列表'
    case 'forbidden':
      return '无权查看该游戏的版本列表'
    case 'rate_limited':
      return '请求过于频繁，请稍后再试'
    default:
      return err?.message || '版本列表加载失败，请重试'
  }
}

async function loadVersions() {
  const seq = ++fetchSeq
  abortController?.abort()
  abortController = typeof AbortController === 'function' ? new AbortController() : null
  loading.value = true
  loadError.value = ''
  try {
    const res = await api.romVersions(props.rom.id, abortController ? { signal: abortController.signal } : undefined)
    if (seq !== fetchSeq) return
    versions.value = Array.isArray(res?.versions) ? res.versions : []
  } catch (err) {
    if (seq !== fetchSeq || err?.aborted) return
    versions.value = []
    loadError.value = formatVersionsError(err)
  } finally {
    if (seq === fetchSeq) loading.value = false
  }
}

function versionName(v) {
  if (!v.parentRomId) return v.versionLabel ? `原版 · ${v.versionLabel}` : '原版'
  return v.versionLabel || '分支版本'
}

onMounted(() => {
  loadVersions()
})

onBeforeUnmount(() => {
  fetchSeq++
  abortController?.abort()
})
</script>

<style scoped>
.mask {
  position: fixed;
  inset: 0;
  background: rgba(15, 23, 42, 0.48);
  backdrop-filter: blur(6px);
  -webkit-backdrop-filter: blur(6px);
  z-index: 300;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 16px;
  animation: fadeIn 0.2s var(--ease-out);
}
@keyframes fadeIn { from { opacity: 0; } to { opacity: 1; } }

.dialog {
  width: 100%;
  max-width: 420px;
  max-height: min(88dvh, 620px);
  overflow-y: auto;
  padding: 20px;
  background: var(--bg-1);
  border: 1px solid var(--border);
  border-radius: var(--r-lg);
  box-shadow: var(--shadow-lg);
  animation: popIn 0.22s var(--ease-spring);
}
@keyframes popIn {
  from { opacity: 0; transform: translateY(8px) scale(0.96); }
  to   { opacity: 1; transform: translateY(0) scale(1); }
}

.dh {
  display: flex;
  justify-content: space-between;
  align-items: flex-start;
  gap: 12px;
  margin-bottom: 14px;
}
.dh-text { min-width: 0; flex: 1; }
.dh h3 {
  margin: 0;
  font-size: 16px;
  font-weight: 600;
  color: var(--text-primary);
}
.sub {
  margin: 4px 0 0;
  font-size: 12px;
  color: var(--text-secondary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.close-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 44px;
  height: 44px;
  margin: -8px -8px 0 0;
  padding: 0;
  color: var(--text-secondary);
  background: transparent;
  border: 1px solid transparent;
  border-radius: var(--r-md);
  cursor: pointer;
  flex-shrink: 0;
}
.close-btn:hover {
  color: var(--text-primary);
  background: var(--bg-2);
}
.close-btn:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
}

.loading { display: flex; flex-direction: column; gap: 8px; padding: 2px 0; }
.row-skeleton { height: 52px; border-radius: var(--r-md); }

.state-box {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 12px;
  padding: 24px 12px;
  border: 1px dashed var(--border-strong);
  border-radius: var(--r-md);
  text-align: center;
}
.state-text {
  margin: 0;
  font-size: 13px;
  color: var(--text-secondary);
}
.retry-btn {
  min-height: 44px;
  padding: 0 18px;
}

.list { display: flex; flex-direction: column; gap: 8px; }
.row {
  display: flex;
  align-items: center;
  gap: 12px;
  width: 100%;
  min-height: 48px;
  padding: 12px 14px;
  border-radius: var(--r-md);
  border: 1px solid var(--border);
  background: var(--bg-1);
  color: var(--text-primary);
  font-family: inherit;
  text-align: left;
  cursor: pointer;
  transition: background var(--t-fast), border-color var(--t-fast), transform var(--t-fast);
}
.row:hover {
  background: var(--bg-2);
  border-color: var(--accent);
  transform: translateX(2px);
}
.row:hover .chev { color: var(--accent); transform: translateX(2px); }
.row:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
}

.row-idx {
  flex-shrink: 0;
  width: 24px;
  height: 24px;
  border-radius: 6px;
  background: var(--bg-3);
  color: var(--text-secondary);
  font-size: 12px;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}
.row:hover .row-idx { background: var(--accent-soft); color: var(--accent); }

.chev {
  color: var(--text-secondary);
  flex-shrink: 0;
  transition: color var(--t-fast), transform var(--t-fast);
}
.left { min-width: 0; flex: 1; }
.name { font-size: 14px; font-weight: 600; color: var(--text-primary); }
.meta { margin-top: 2px; font-size: 12px; color: var(--text-secondary); }

@media (max-width: 480px) {
  .mask { padding: 12px; }
  .dialog { padding: 16px; }
}
</style>
