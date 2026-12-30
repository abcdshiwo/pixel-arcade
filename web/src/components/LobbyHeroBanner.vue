<template>
  <section class="lobby-hero" data-testid="lobby-hero-banner" aria-label="联机大厅快捷入口">
    <div class="lobby-hero-main">
      <div class="lobby-summary-row">
        <span class="lobby-kicker">
          <span class="lobby-led" :class="{ active: vacantRooms.length > 0 }" aria-hidden="true"></span>
          联机大厅
        </span>
        <p v-if="loading && !rooms.length" class="lobby-summary-text lobby-summary-muted" aria-live="polite">
          正在获取实时房间状态…
        </p>
        <p v-else-if="loadError" class="lobby-summary-text lobby-summary-error" role="alert" data-testid="lobby-load-error">
          {{ loadError }}
          <button
            v-if="loadErrorCode !== 'guest_play_disabled'"
            type="button"
            class="lobby-retry-inline"
            data-testid="lobby-retry-btn"
            @click="loadPublicRooms"
          >
            重试
          </button>
        </p>
        <p v-else class="lobby-summary-text">
          <template v-if="vacantRooms.length > 0">
            当前 <strong>{{ vacantRooms.length }}</strong> 个房间缺 2P，点一下就能进房一起玩！
          </template>
          <template v-else-if="openRoomsCount > 0 && waitingHostCount === openRoomsCount">
            <strong>{{ openRoomsCount }}</strong> 个房间等待房主回来，也可开新房一起玩
          </template>
          <template v-else-if="openRoomsCount > 0">
            当前 <strong>{{ openRoomsCount }}</strong> 个公开房间在线，可观战或开一间邀好友一起玩
          </template>
          <template v-else>
            发链接或输入 6 位房间码，和朋友异地同屏双打
          </template>
        </p>
        <router-link to="/rooms" class="lobby-enter-mobile" aria-label="进入联机大厅">大厅 ›</router-link>
      </div>

      <div class="lobby-pills-slot">
        <ul v-if="featuredVacantRooms.length > 0" class="lobby-pills" aria-label="缺 2P 房间推荐">
          <li v-for="r in featuredVacantRooms" :key="r.code || r.id" class="lobby-pill-item">
            <button
              type="button"
              class="lobby-vacant-pill"
              data-testid="lobby-vacant-pill"
              @click="joinByCode(r.code)"
            >
              <span class="pill-dot" aria-hidden="true"></span>
              <span class="pill-title">《{{ resolveRoomGameTitle(r) }}》 · 缺 2P</span>
            </button>
          </li>
        </ul>
      </div>

      <p v-if="quickMatchHint" class="lobby-hint" role="status" data-testid="lobby-quick-match-hint">
        {{ quickMatchHint }}
      </p>
    </div>

    <div class="lobby-hero-controls">
      <router-link
        v-if="loadErrorCode === 'guest_play_disabled'"
        to="/auth?redirect=/rooms"
        class="lobby-quick-btn"
        data-testid="lobby-quick-login-btn"
      >
        登录后加入
      </router-link>
      <button
        v-else
        type="button"
        class="lobby-quick-btn"
        data-testid="lobby-quick-match-btn"
        :disabled="quickMatching"
        @click="onQuickMatch"
      >
        {{ quickMatching ? '匹配中…' : '快速加入 2P' }}
      </button>

      <form class="lobby-code-form" @submit.prevent="onSubmitCode">
        <input
          v-model="codeDraft"
          type="text"
          class="lobby-code-input"
          data-testid="lobby-code-input"
          placeholder="输入房间码"
          aria-label="输入房间码"
          maxlength="8"
          autocomplete="off"
          spellcheck="false"
        />
        <button
          type="submit"
          class="lobby-code-submit"
          data-testid="lobby-code-submit"
          :disabled="!cleanCode"
        >
          进房
        </button>
      </form>

      <router-link to="/rooms" class="lobby-enter-link" data-testid="lobby-enter-rooms">
        进入大厅
      </router-link>
    </div>
  </section>
</template>

<script setup>
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../api/client.js'
import { getArcadeTitle } from '../utils/arcadeTitles.js'
import { persistRoomJoinHandoff } from '../utils/roomTicket.js'

const POLL_INTERVAL_MS = 30_000

const router = useRouter()

const rooms = ref([])
const loading = ref(true)
const loadError = ref('')
const loadErrorCode = ref('')
const codeDraft = ref('')
const quickMatching = ref(false)
const quickMatchHint = ref('')

let hintTimer = null
let pollTimer = null
let roomsSeq = 0
let roomsAbortController = null

const openRoomsCount = computed(() => rooms.value.length)
const waitingHostCount = computed(() =>
  rooms.value.filter((r) => r && r.hostOnline === false).length,
)
const vacantRooms = computed(() =>
  rooms.value.filter(
    (r) => r && r.hostOnline === true && r.allowPlay !== false && r.hasVacantP2 !== false && !r.hasPassword,
  ),
)
const featuredVacantRooms = computed(() => vacantRooms.value.slice(0, 3))
const cleanCode = computed(() => codeDraft.value.replace(/[^a-zA-Z0-9]/g, '').toUpperCase())

function showHint(msg) {
  quickMatchHint.value = msg
  if (hintTimer) clearTimeout(hintTimer)
  hintTimer = setTimeout(() => {
    quickMatchHint.value = ''
    hintTimer = null
  }, 4200)
}

function resolveRoomGameTitle(room) {
  const localized = getArcadeTitle({
    localizedTitle: room?.localizedTitle || room?.romLocalizedTitle || null,
    coreName: room?.romCoreName || room?.coreName,
    setName: room?.romSetName || room?.setName,
    setNameNormalized:
      room?.romSetName || room?.romSetNameNormalized || room?.setNameNormalized || room?.setName,
    title: room?.romTitle || room?.title,
    originalTitle: room?.romOriginalTitle || room?.originalTitle || room?.romTitle,
    versionLabel: room?.romVersionLabel,
    variantKind: room?.romVariantKind,
    platform: room?.romPlatform,
  })
  return localized?.titleZh || room?.romTitle || room?.name || room?.code || '联机游戏'
}

function formatRoomsLoadError(err) {
  switch (err?.code) {
    case 'guest_play_disabled':
      return '登录后可查看实时公开房间'
    case 'netplay_disabled':
      return '管理员已关闭联机功能'
    case 'network_error':
      return '网络连接失败，暂时无法获取房间列表'
    case 'timeout':
      return '获取房间列表超时'
    case 'rate_limited':
      return '请求过于频繁，请稍后重试'
    default:
      return err?.message || '房间状态加载失败'
  }
}

function formatQuickMatchError(err) {
  const code = err?.code || err?.data?.code
  if (code === 'no_vacant_room' || (err?.status === 404 && !code)) {
    return '暂无空位公开房，去选款游戏开一间吧'
  }
  if (code === 'guest_play_disabled') {
    return '当前需登录后才能加入联机房间'
  }
  if (code === 'netplay_disabled') {
    return '管理员已关闭联机功能'
  }
  if (code === 'rate_limited') {
    return '操作太频繁，请稍后再试'
  }
  if (code === 'network_error') {
    return '网络连接失败，请检查网络后重试'
  }
  if (code === 'timeout') {
    return '匹配请求超时，请重试'
  }
  return err?.message || '快速匹配失败，请稍后重试'
}

function persistJoinHandoff(code, res) {
  persistRoomJoinHandoff(code, {
    room: res?.room && typeof res.room === 'object' ? res.room : null,
    ticket: res?.ticket || '',
    reserveToken: res?.reserveToken || '',
  })
}

async function loadPublicRooms() {
  if (typeof api?.roomsPublic !== 'function') {
    loading.value = false
    return
  }
  const seq = ++roomsSeq
  roomsAbortController?.abort()
  roomsAbortController = typeof AbortController === 'function' ? new AbortController() : null
  if (!rooms.value.length) loading.value = true
  loadError.value = ''
  loadErrorCode.value = ''

  try {
    const res = await api.roomsPublic(
      undefined,
      roomsAbortController ? { signal: roomsAbortController.signal } : undefined,
    )
    if (seq !== roomsSeq) return
    rooms.value = Array.isArray(res?.rooms) ? res.rooms : []
    loadError.value = ''
    loadErrorCode.value = ''
  } catch (err) {
    if (seq !== roomsSeq || err?.aborted) return
    if (!rooms.value.length) {
      rooms.value = []
    }
    loadErrorCode.value = err?.code || ''
    loadError.value = formatRoomsLoadError(err)
    if (err?.code === 'guest_play_disabled') {
      stopPolling()
    }
  } finally {
    if (seq === roomsSeq) loading.value = false
  }
}

function isTabVisible() {
  if (typeof document === 'undefined') return true
  return document.visibilityState !== 'hidden'
}

function stopPolling() {
  if (pollTimer !== null) {
    clearInterval(pollTimer)
    pollTimer = null
  }
}

function startPolling() {
  stopPolling()
  if (!isTabVisible()) return
  pollTimer = setInterval(() => {
    if (!isTabVisible()) {
      stopPolling()
      return
    }
    loadPublicRooms()
  }, POLL_INTERVAL_MS)
}

function onVisibilityChange() {
  if (isTabVisible()) {
    loadPublicRooms()
    startPolling()
  } else {
    stopPolling()
    roomsAbortController?.abort()
  }
}

function joinByCode(rawCode) {
  const normalized = String(rawCode || '').replace(/[^a-zA-Z0-9]/g, '').toUpperCase()
  if (!normalized) return
  router.push(`/join/${encodeURIComponent(normalized)}`)
}

function onSubmitCode() {
  if (!cleanCode.value) return
  const target = cleanCode.value
  codeDraft.value = ''
  router.push(`/join/${encodeURIComponent(target)}`)
}

async function onQuickMatch() {
  if (quickMatching.value) return
  quickMatchHint.value = ''
  if (typeof api?.roomQuickMatch !== 'function') {
    const localCandidate = vacantRooms.value[0]
    if (localCandidate?.code) {
      joinByCode(localCandidate.code)
    } else {
      showHint('暂无空位公开房，去选款游戏开一间吧')
    }
    return
  }

  quickMatching.value = true
  try {
    const res = await api.roomQuickMatch()
    const matchedCode = res?.room?.code || res?.code
    if (matchedCode) {
      persistJoinHandoff(matchedCode, res)
      joinByCode(matchedCode)
    } else {
      showHint('暂无空位公开房，去选款游戏开一间吧')
    }
  } catch (err) {
    showHint(formatQuickMatchError(err))
  } finally {
    quickMatching.value = false
  }
}

defineExpose({
  refresh: () => {
    loadPublicRooms()
    startPolling()
  },
})

onMounted(() => {
  loadPublicRooms()
  startPolling()
  if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
    document.addEventListener('visibilitychange', onVisibilityChange)
  }
})

onBeforeUnmount(() => {
  roomsSeq++
  stopPolling()
  roomsAbortController?.abort()
  if (hintTimer) clearTimeout(hintTimer)
  if (typeof document !== 'undefined' && typeof document.removeEventListener === 'function') {
    document.removeEventListener('visibilitychange', onVisibilityChange)
  }
})
</script>

<style scoped>
.lobby-hero {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  min-height: 76px;
  margin: 14px 0 6px;
  padding: 12px 16px;
  color: var(--arcade-text, var(--text-primary, #f1f8fa));
  background: var(--arcade-panel, var(--bg-1, #0d151d));
  border: 1px solid var(--arcade-line-strong, var(--border-strong, #31505b));
  border-radius: 6px;
  box-shadow: 0 8px 24px rgba(0, 0, 0, 0.14);
}

.lobby-hero-main {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
  flex: 1;
}

.lobby-summary-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px 10px;
}

.lobby-kicker {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 22px;
  padding: 0 8px;
  color: var(--arcade-cyan, var(--accent, #21e6ff));
  background: var(--accent-soft, rgba(33, 230, 255, 0.1));
  border: 1px solid var(--accent-ring, rgba(33, 230, 255, 0.35));
  border-radius: 4px;
  font-family: var(--font-mono, ui-monospace, monospace);
  font-size: 11px;
  font-weight: 700;
  white-space: nowrap;
}

.lobby-led {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--arcade-cyan, var(--accent, #21e6ff));
}

.lobby-led.active {
  background: var(--arcade-green, var(--sys-green, #4dff88));
}

.lobby-summary-text {
  margin: 0;
  color: var(--arcade-text, var(--text-primary, #f1f8fa));
  font-size: 13px;
  line-height: 1.45;
}

.lobby-summary-muted {
  color: var(--arcade-muted, var(--text-secondary, #b5c7cc));
}

.lobby-summary-error {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  color: var(--arcade-amber-text, var(--sys-yellow, #ffc247));
}

.lobby-retry-inline {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-height: 28px;
  padding: 0 10px;
  color: var(--arcade-text, var(--text-primary, #f1f8fa));
  background: var(--arcade-raised, var(--bg-2, #101922));
  border: 1px solid var(--arcade-line-strong, var(--border-strong, #31505b));
  border-radius: 4px;
  font-family: inherit;
  font-size: 12px;
  font-weight: 600;
  text-decoration: none;
  cursor: pointer;
}

.lobby-retry-inline:hover {
  border-color: var(--arcade-cyan, var(--accent, #21e6ff));
}

.lobby-summary-text strong {
  color: var(--arcade-green-text, var(--sys-green, #4dff88));
  font-family: var(--font-mono, ui-monospace, monospace);
  font-weight: 750;
}

.lobby-pills-slot {
  min-height: 0;
}

.lobby-pills {
  display: flex;
  flex-wrap: wrap;
  gap: 7px;
  margin: 0;
  padding: 0;
  list-style: none;
}

.lobby-pill-item {
  min-width: 0;
  max-width: 100%;
}

.lobby-vacant-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: min(280px, 100%);
  min-height: 30px;
  padding: 4px 11px;
  color: var(--arcade-text, var(--text-primary, #d9ffe7));
  background: var(--arcade-green-soft, rgba(77, 255, 136, 0.12));
  border: 1px solid var(--arcade-green-border, rgba(77, 255, 136, 0.42));
  border-radius: 999px;
  font-family: inherit;
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  transition: background 0.15s ease, border-color 0.15s ease, transform 0.12s ease;
}

.lobby-vacant-pill:hover {
  border-color: var(--arcade-green-text, var(--sys-green, #4dff88));
  transform: translateY(-1px);
}

.lobby-vacant-pill:focus-visible {
  outline: 2px solid var(--arcade-cyan, var(--accent, #21e6ff));
  outline-offset: 2px;
}

.pill-dot {
  width: 6px;
  height: 6px;
  flex-shrink: 0;
  border-radius: 50%;
  background: var(--arcade-green-text, var(--sys-green, #4dff88));
}

.pill-title {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.lobby-hint {
  margin: 0;
  color: var(--arcade-amber-text, var(--sys-yellow, #ffc247));
  font-size: 12px;
  font-weight: 600;
}

.lobby-hero-controls {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  justify-content: flex-end;
  gap: 8px;
  flex-shrink: 0;
}

.lobby-quick-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-height: 38px;
  padding: 0 14px;
  color: var(--green-action-ink, #052010);
  background: var(--green-action, #4dff88);
  border: 1px solid var(--green-action-border, #16a34a);
  border-radius: var(--r-xs, 4px);
  font-family: inherit;
  font-size: 13px;
  font-weight: 760;
  text-decoration: none;
  white-space: nowrap;
  cursor: pointer;
  transition: background 0.15s ease, box-shadow 0.15s ease;
}

.lobby-quick-btn:hover:not(:disabled) {
  background: var(--green-action-hover, #72ffa0);
}

.lobby-quick-btn:focus-visible {
  outline: 2px solid var(--arcade-cyan, var(--accent, #21e6ff));
  outline-offset: 2px;
}

.lobby-quick-btn:disabled {
  opacity: 0.65;
  cursor: not-allowed;
}

.lobby-code-form {
  display: inline-flex;
  align-items: center;
  min-height: 38px;
  background: var(--arcade-input-bg, var(--bg-0, #060b10));
  border: 1px solid var(--arcade-line-strong, var(--border-strong, #31505b));
  border-radius: 4px;
  overflow: hidden;
}

.lobby-code-form:focus-within {
  border-color: var(--arcade-cyan, var(--accent, #21e6ff));
  box-shadow: 0 0 0 2px var(--accent-ring, rgba(33, 230, 255, 0.18));
}

.lobby-code-input {
  width: 108px;
  min-height: 36px;
  padding: 0 10px;
  color: var(--arcade-text, var(--text-primary, #f1f8fa));
  background: transparent;
  border: 0;
  outline: 0;
  font-family: var(--font-mono, ui-monospace, monospace);
  font-size: 13px;
  text-transform: uppercase;
}

.lobby-code-input::placeholder {
  color: var(--arcade-dim, var(--text-tertiary, #8fa3aa));
  font-family: inherit;
  text-transform: none;
}

.lobby-code-submit {
  min-height: 36px;
  padding: 0 12px;
  color: var(--arcade-cyan, var(--accent, #21e6ff));
  background: var(--accent-soft, rgba(33, 230, 255, 0.1));
  border: 0;
  border-left: 1px solid var(--arcade-line, var(--border, #1c3038));
  font-family: inherit;
  font-size: 13px;
  font-weight: 700;
  white-space: nowrap;
  cursor: pointer;
  transition: background 0.15s ease, color 0.15s ease;
}

.lobby-code-submit:hover:not(:disabled) {
  color: var(--avatar-text, #03151a);
  background: var(--arcade-cyan, var(--accent, #21e6ff));
}

.lobby-code-submit:disabled {
  color: var(--arcade-dim, var(--text-tertiary, #8fa3aa));
  background: transparent;
  cursor: not-allowed;
}

.lobby-enter-mobile {
  display: none;
  margin-left: auto;
  color: var(--arcade-cyan, var(--accent));
  font-size: 12px;
  font-weight: 650;
  text-decoration: none;
  white-space: nowrap;
}

.lobby-enter-link {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-height: 38px;
  padding: 0 12px;
  color: var(--arcade-text, var(--text-primary, #f1f8fa));
  background: var(--arcade-raised, var(--bg-2, #101922));
  border: 1px solid var(--arcade-line-strong, var(--border-strong, #31505b));
  border-radius: 4px;
  font-size: 13px;
  font-weight: 650;
  text-decoration: none;
  white-space: nowrap;
  transition: color 0.15s ease, border-color 0.15s ease, background 0.15s ease;
}

.lobby-enter-link:hover {
  border-color: var(--arcade-cyan, var(--accent, #21e6ff));
}

.lobby-enter-link:focus-visible {
  outline: 2px solid var(--arcade-cyan, var(--accent, #21e6ff));
  outline-offset: 2px;
}

@media (max-width: 960px) {
  .lobby-hero {
    flex-direction: column;
    align-items: stretch;
    gap: 12px;
  }
  .lobby-hero-controls {
    justify-content: flex-start;
  }
}

@media (max-width: 768px), (pointer: coarse) {
  .lobby-quick-btn,
  .lobby-code-form,
  .lobby-code-input,
  .lobby-code-submit,
  .lobby-enter-link,
  .lobby-vacant-pill,
  .lobby-retry-inline {
    min-height: 44px;
  }
  .lobby-code-input {
    font-size: 16px;
  }
}

@media (max-width: 600px) {
  .lobby-hero {
    margin: 8px 0 4px;
    padding: 8px 10px;
    gap: 6px;
    min-height: 0;
  }
  .lobby-hero-main {
    gap: 5px;
  }
  .lobby-summary-row {
    flex-wrap: nowrap;
    gap: 6px;
  }
  .lobby-summary-text {
    font-size: 12px;
    line-height: 1.3;
    min-width: 0;
    flex: 1;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .lobby-retry-inline {
    min-height: 26px;
    padding: 0 7px;
    font-size: 11px;
  }
  .lobby-pills {
    flex-wrap: nowrap;
    overflow-x: auto;
    scrollbar-width: none;
    gap: 5px;
  }
  .lobby-pills::-webkit-scrollbar { display: none; }
  .lobby-vacant-pill {
    min-height: 28px;
    padding: 2px 9px;
    font-size: 11px;
  }
  .lobby-enter-mobile {
    display: inline-flex;
    align-items: center;
    min-height: 28px;
    padding: 0 2px;
  }
  .lobby-hero-controls {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr);
    gap: 6px;
    align-items: center;
  }
  .lobby-quick-btn {
    grid-column: auto;
    min-height: 36px;
    padding: 0 10px;
    font-size: 12px;
  }
  .lobby-code-form {
    width: 100%;
    min-height: 36px;
  }
  .lobby-code-input {
    flex: 1;
    width: auto;
    min-width: 0;
    min-height: 34px;
    padding: 0 8px;
    font-size: 16px;
  }
  .lobby-code-submit {
    min-height: 34px;
    padding: 0 9px;
    font-size: 12px;
  }
  .lobby-enter-link {
    display: none;
  }
}
</style>
