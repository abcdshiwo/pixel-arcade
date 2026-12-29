<template>
  <section class="lobby-hero" data-testid="lobby-hero-banner" aria-label="联机大厅快捷入口">
    <div class="lobby-hero-main">
      <div class="lobby-summary-row">
        <span class="lobby-kicker">
          <span class="lobby-led" :class="{ active: vacantRooms.length > 0 }" aria-hidden="true"></span>
          联机大厅
        </span>
        <p class="lobby-summary-text">
          <template v-if="vacantRooms.length > 0">
            当前 <strong>{{ vacantRooms.length }}</strong> 个房间缺 2P，点一下就能进房一起玩！
          </template>
          <template v-else-if="openRoomsCount > 0">
            当前 <strong>{{ openRoomsCount }}</strong> 个公开房间在线，可进房围观或自己开一间邀好友一起玩
          </template>
          <template v-else>
            和朋友异地同屏双打！点任意游戏即可开房，或输入好友发来的 6 位房间码
          </template>
        </p>
      </div>

      <div v-if="featuredVacantRooms.length > 0" class="lobby-pills" role="list" aria-label="缺 2P 房间推荐">
        <button
          v-for="r in featuredVacantRooms"
          :key="r.code || r.id"
          type="button"
          class="lobby-vacant-pill"
          data-testid="lobby-vacant-pill"
          @click="joinByCode(r.code)"
        >
          <span class="pill-dot" aria-hidden="true"></span>
          <span class="pill-title">《{{ resolveRoomGameTitle(r) }}》 · 缺 2P</span>
        </button>
      </div>

      <p v-if="quickMatchHint" class="lobby-hint" role="status" data-testid="lobby-quick-match-hint">
        {{ quickMatchHint }}
      </p>
    </div>

    <div class="lobby-hero-controls">
      <button
        type="button"
        class="lobby-quick-btn"
        data-testid="lobby-quick-match-btn"
        :disabled="quickMatching"
        @click="onQuickMatch"
      >
        {{ quickMatching ? '匹配中…' : '⚡ 快速加入 2P' }}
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

const router = useRouter()

const rooms = ref([])
const codeDraft = ref('')
const quickMatching = ref(false)
const quickMatchHint = ref('')
let hintTimer = null

const openRoomsCount = computed(() => rooms.value.length)
const vacantRooms = computed(() =>
  rooms.value.filter((r) => r && r.allowPlay !== false && r.hasVacantP2 !== false && !r.hasPassword),
)
const featuredVacantRooms = computed(() => vacantRooms.value.slice(0, 3))
const cleanCode = computed(() => codeDraft.value.replace(/[^a-zA-Z0-9]/g, '').toUpperCase())

function showHint(msg) {
  quickMatchHint.value = msg
  if (hintTimer) clearTimeout(hintTimer)
  hintTimer = setTimeout(() => {
    quickMatchHint.value = ''
    hintTimer = null
  }, 3600)
}

function resolveRoomGameTitle(room) {
  const localized = getArcadeTitle({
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

async function loadPublicRooms() {
  if (typeof api?.roomsPublic !== 'function') return
  try {
    const res = await api.roomsPublic()
    rooms.value = Array.isArray(res?.rooms) ? res.rooms : []
  } catch {
    rooms.value = []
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
      joinByCode(matchedCode)
    } else {
      showHint('暂无空位公开房，去选款游戏开一间吧')
    }
  } catch {
    showHint('暂无空位公开房，去选款游戏开一间吧')
  } finally {
    quickMatching.value = false
  }
}

onMounted(() => {
  loadPublicRooms()
})

onBeforeUnmount(() => {
  if (hintTimer) clearTimeout(hintTimer)
})
</script>

<style scoped>
.lobby-hero {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  margin: 14px 0 6px;
  padding: 12px 16px;
  color: var(--arcade-text, #f1f8fa);
  background: linear-gradient(135deg, rgba(16, 25, 34, 0.95), rgba(10, 16, 22, 0.96));
  border: 1px solid var(--arcade-line-strong, #31505b);
  border-radius: 6px;
  box-shadow: 0 8px 24px rgba(0, 0, 0, 0.24), inset 0 1px 0 rgba(33, 230, 255, 0.08);
}

.lobby-hero-main {
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-width: 0;
  flex: 1;
}

.lobby-summary-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 10px;
}

.lobby-kicker {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 22px;
  padding: 0 8px;
  color: var(--arcade-cyan, #21e6ff);
  background: rgba(33, 230, 255, 0.1);
  border: 1px solid rgba(33, 230, 255, 0.35);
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
  background: var(--arcade-cyan, #21e6ff);
  box-shadow: 0 0 6px rgba(33, 230, 255, 0.65);
}

.lobby-led.active {
  background: var(--arcade-green, #4dff88);
  box-shadow: 0 0 8px rgba(77, 255, 136, 0.8);
}

.lobby-summary-text {
  margin: 0;
  color: var(--arcade-text, #f1f8fa);
  font-size: 13px;
  line-height: 1.45;
}

.lobby-summary-text strong {
  color: var(--arcade-green, #4dff88);
  font-family: var(--font-mono, ui-monospace, monospace);
  font-weight: 750;
}

.lobby-pills {
  display: flex;
  flex-wrap: wrap;
  gap: 7px;
}

.lobby-vacant-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: 280px;
  height: 26px;
  padding: 0 10px;
  color: #d9ffe7;
  background: rgba(77, 255, 136, 0.1);
  border: 1px solid rgba(77, 255, 136, 0.38);
  border-radius: 999px;
  font-family: inherit;
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  transition: background 0.15s ease, border-color 0.15s ease, transform 0.12s ease;
}

.lobby-vacant-pill:hover {
  color: #fff;
  background: rgba(77, 255, 136, 0.2);
  border-color: rgba(77, 255, 136, 0.68);
  transform: translateY(-1px);
}

.pill-dot {
  width: 6px;
  height: 6px;
  flex-shrink: 0;
  border-radius: 50%;
  background: var(--arcade-green, #4dff88);
}

.pill-title {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.lobby-hint {
  margin: 0;
  color: var(--arcade-amber, #ffc247);
  font-size: 12px;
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
  height: 34px;
  padding: 0 13px;
  color: #04190d;
  background: var(--arcade-green, #4dff88);
  border: 1px solid #9effbe;
  border-radius: 4px;
  font-family: inherit;
  font-size: 12px;
  font-weight: 760;
  white-space: nowrap;
  cursor: pointer;
  transition: background 0.15s ease, box-shadow 0.15s ease;
}

.lobby-quick-btn:hover:not(:disabled) {
  background: #72ffa0;
  box-shadow: 0 0 16px rgba(77, 255, 136, 0.28);
}

.lobby-quick-btn:disabled {
  opacity: 0.6;
  cursor: not-allowed;
}

.lobby-code-form {
  display: inline-flex;
  align-items: center;
  height: 34px;
  background: #060b10;
  border: 1px solid var(--arcade-line-strong, #31505b);
  border-radius: 4px;
  overflow: hidden;
}

.lobby-code-form:focus-within {
  border-color: var(--arcade-cyan, #21e6ff);
  box-shadow: 0 0 0 2px rgba(33, 230, 255, 0.14);
}

.lobby-code-input {
  width: 96px;
  height: 100%;
  padding: 0 9px;
  color: var(--arcade-text, #f1f8fa);
  background: transparent;
  border: 0;
  outline: 0;
  font-family: var(--font-mono, ui-monospace, monospace);
  font-size: 12px;
  text-transform: uppercase;
}

.lobby-code-input::placeholder {
  color: var(--arcade-dim, #687e85);
  font-family: inherit;
  text-transform: none;
}

.lobby-code-submit {
  height: 100%;
  padding: 0 10px;
  color: var(--arcade-cyan, #21e6ff);
  background: rgba(33, 230, 255, 0.1);
  border: 0;
  border-left: 1px solid var(--arcade-line, #1c3038);
  font-family: inherit;
  font-size: 12px;
  font-weight: 700;
  white-space: nowrap;
  cursor: pointer;
  transition: background 0.15s ease, color 0.15s ease;
}

.lobby-code-submit:hover:not(:disabled) {
  color: #03151a;
  background: var(--arcade-cyan, #21e6ff);
}

.lobby-code-submit:disabled {
  color: var(--arcade-dim, #687e85);
  background: transparent;
  cursor: not-allowed;
}

.lobby-enter-link {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  height: 34px;
  padding: 0 11px;
  color: var(--arcade-muted, #9aafb5);
  background: rgba(255, 255, 255, 0.03);
  border: 1px solid var(--arcade-line-strong, #31505b);
  border-radius: 4px;
  font-size: 12px;
  font-weight: 650;
  text-decoration: none;
  white-space: nowrap;
  transition: color 0.15s ease, border-color 0.15s ease, background 0.15s ease;
}

.lobby-enter-link:hover {
  color: var(--arcade-text, #f1f8fa);
  background: var(--arcade-raised, #101922);
  border-color: var(--arcade-cyan, #21e6ff);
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

@media (max-width: 540px) {
  .lobby-hero {
    padding: 11px 12px;
  }
  .lobby-hero-controls {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    gap: 8px;
  }
  .lobby-quick-btn {
    grid-column: 1 / -1;
  }
  .lobby-code-form {
    width: 100%;
  }
  .lobby-code-input {
    flex: 1;
    width: auto;
    min-width: 0;
  }
}
</style>
