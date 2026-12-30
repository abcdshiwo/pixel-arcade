<template>
  <main class="rooms-page container">
    <header class="page-head">
      <div>
        <h1 class="page-title">联机大厅</h1>
        <p class="page-sub">和朋友一起开房联机，支持多平台家用机和街机 · 公开房间可直接加入 2P 或观战</p>
      </div>
      <div class="page-head-actions">
        <template v-if="guestBlocked">
          <router-link
            to="/auth?redirect=/rooms"
            class="btn btn-quick-match"
            data-testid="rooms-quick-match-login"
          >
            登录后快速加入
          </router-link>
        </template>
        <template v-else>
          <button
            type="button"
            class="btn btn-quick-match"
            data-testid="rooms-quick-match-btn"
            :disabled="quickMatching"
            @click="onQuickMatch"
          >
            {{ quickMatching ? '匹配中…' : '⚡ 快速加入缺 2P 房间' }}
          </button>
          <button type="button" class="btn" @click="showJoin = true">输入房间码</button>
        </template>
        <button v-if="isAuthed" type="button" class="btn btn-primary" @click="showCreate = true">创建房间</button>
        <router-link v-else to="/auth?redirect=/rooms" class="btn btn-primary">登录后创建</router-link>
      </div>
    </header>

    <p v-if="quickMatchNotice" class="quick-match-notice" role="status" data-testid="rooms-quick-match-notice">
      {{ quickMatchNotice }}
    </p>

    <section v-if="isAuthed && myOpenRooms.length" class="section">
      <h2 class="section-title">我当房主的房间</h2>
      <div class="list">
        <article
          v-for="r in myOpenRooms"
          :key="r.id"
          class="row is-mine"
          @click="resume(r)"
        >
          <div class="row-main">
            <div class="row-title">
              <span class="name">{{ r.name }}</span>
              <span class="badge badge-warn">房主</span>
              <span v-if="r.hasPassword" class="badge">需密码</span>
              <span class="badge" :class="r.isPublic ? 'badge-success' : ''">
                {{ r.isPublic ? '公开' : '私密' }}
              </span>
              <span v-if="r.allowPlay === false" class="badge">仅观战</span>
              <span
                v-else-if="r.hostOnline === false"
                class="badge"
              >等待房主</span>
              <span
                v-else-if="r.hasVacantP2 !== false"
                class="badge badge-success badge-vacant-p2"
                data-testid="vacant-p2-badge"
              >缺 2P · 来一起玩</span>
              <span v-else class="badge">2P 已满 · 可观战</span>
              <span v-if="r.onlineCount > 0" class="badge">{{ r.onlineCount }} 人在线</span>
            </div>
            <div class="row-meta">
              <span class="meta-item">
                <span class="pc-dot" :style="{ background: platformColor(r.romPlatform) }"></span>
                <span class="meta-plat">{{ platformLabel(r.romPlatform) }}</span>
                <span class="meta-sep">·</span>
                <span class="room-game-title-wrap">
                  <span class="room-game-title">{{ roomTitle(r).titleZh }}</span>
                  <span v-if="roomTitle(r).showEnglish" class="room-game-title-en">{{ roomTitle(r).titleEn }}</span>
                </span>
                <span v-if="r.romVersionLabel" class="meta-ver">· {{ r.romVersionLabel }}</span>
              </span>
              <code class="meta-code">{{ r.code }}</code>
            </div>
          </div>
          <div class="row-actions" @click.stop>
            <button type="button" class="btn btn-sm btn-primary" @click="resume(r)">进入</button>
            <button type="button" class="btn btn-sm" data-testid="room-row-share-btn" @click.stop="openRoomShare(r)">分享</button>
            <button type="button" class="btn btn-sm" @click="editRoom = r">编辑</button>
            <button type="button" class="btn btn-sm btn-danger" @click="closeRoom(r)">关闭</button>
          </div>
        </article>
      </div>
    </section>

    <section class="section">
      <h2 class="section-title">公开房间</h2>

      <div v-if="loading" class="state" role="status">
        <span class="spinner" aria-hidden="true"></span> 加载中…
      </div>
      <div v-else-if="guestDisabled" class="empty-state panel-card" data-testid="rooms-guest-disabled">
        <h3>登录后查看联机大厅</h3>
        <p>当前站点已关闭游客查看联机房间，登录或注册后就能一起开房联机啦。</p>
        <router-link to="/auth?redirect=/rooms" class="btn btn-primary">去登录 / 注册</router-link>
      </div>
      <div v-else-if="loadError" class="empty-state panel-card" role="alert" data-testid="rooms-load-error">
        <h3>加载房间失败</h3>
        <p>{{ loadError }}</p>
        <button type="button" class="btn btn-primary" data-testid="rooms-retry-btn" @click="load()">重试</button>
      </div>
      <div v-else-if="!publicRooms.length" class="empty-state">
        <h3>还没有公开房间</h3>
        <p>第一个创建房间的就是你啦</p>
      </div>
      <template v-else>
        <div class="list">
          <article
            v-for="r in publicRooms"
            :key="r.id"
            class="row"
            :class="{ offline: r.hostOnline === false }"
            @click="pickRoom(r)"
          >
            <div class="row-main">
              <div class="row-title">
                <span class="name">{{ r.name }}</span>
                <span
                  class="badge"
                  :class="r.hostOnline === false ? '' : 'badge-success'"
                >
                  <span class="dot" :class="{ on: r.hostOnline !== false, off: r.hostOnline === false }"></span>
                  {{ r.hostOnline === false ? '等待房主' : '在线' }}
                </span>
                <span v-if="r.allowPlay === false" class="badge">仅观战</span>
                <span
                  v-else-if="r.hostOnline !== false && r.hasVacantP2 !== false"
                  class="badge badge-success badge-vacant-p2"
                  data-testid="vacant-p2-badge"
                >缺 2P · 来一起玩</span>
                <span v-else-if="r.hostOnline !== false" class="badge">2P 已满 · 可观战</span>
                <span v-if="r.onlineCount > 0" class="badge">{{ r.onlineCount }} 人在线</span>
                <span v-if="r.hasPassword" class="badge">需密码</span>
              </div>
              <div class="row-meta">
                <span class="meta-item">
                  <span class="pc-dot" :style="{ background: platformColor(r.romPlatform) }"></span>
                  <span class="meta-plat">{{ platformLabel(r.romPlatform) }}</span>
                  <span class="meta-sep">·</span>
                  <span class="room-game-title-wrap">
                    <span class="room-game-title">{{ roomTitle(r).titleZh }}</span>
                    <span v-if="roomTitle(r).showEnglish" class="room-game-title-en">{{ roomTitle(r).titleEn }}</span>
                  </span>
                  <span v-if="r.romVersionLabel" class="meta-ver">· {{ r.romVersionLabel }}</span>
                </span>
                <span class="meta-item">房主 @{{ r.hostUsername }}</span>
                <code class="meta-code">{{ r.code }}</code>
              </div>
            </div>
            <div class="row-actions" @click.stop>
              <button type="button" class="btn btn-sm" data-testid="room-row-share-btn" @click.stop="openRoomShare(r)">
                分享
              </button>
              <button type="button" class="btn btn-sm btn-primary" @click="pickRoom(r)">
                {{ roomActionLabel(r) }}
              </button>
            </div>
          </article>
        </div>

        <div v-if="hasMorePublic" class="load-more-wrap">
          <button
            type="button"
            class="btn"
            :disabled="loadingMore"
            @click="loadMorePublic"
          >
            {{ loadingMore ? '加载中…' : '加载更多房间' }}
          </button>
        </div>
      </template>
    </section>

    <CreateRoomDialog v-if="showCreate" @close="showCreate = false" @created="onCreated" />
    <JoinRoomDialog
      v-if="showJoin || pendingRoom"
      :room="pendingRoom"
      @close="showJoin = false; pendingRoom = null"
      @joined="onJoined"
    />
    <EditRoomDialog v-if="editRoom" :room="editRoom" @close="editRoom = null" @updated="onEdited" />
    <ShareCardDialog
      :open="showShareCard"
      :mode="shareMode"
      :room-code="shareRoomCode"
      :room-name="shareRoomName"
      :host-username="shareHostUsername"
      :has-password="shareHasPassword"
      :has-vacant-p2="shareHasVacantP2"
      :host-online="shareHostOnline"
      :rom-id="shareRomId"
      :game-title="shareGameTitle"
      :game-title-en="shareGameTitleEn"
      :platform="sharePlatform"
      :thumbnail-url="shareThumbnailUrl"
      :live-preview-blob="sharePreviewBlob"
      @close="showShareCard = false"
    />
  </main>
</template>

<script setup>
import { ref, computed, watch, onMounted, onBeforeUnmount } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../api/client.js'
import { useAuth } from '../composables/useAuth.js'
import { useDialog, useToast } from '../composables/useDialog.js'
import { useSettings } from '../composables/useSettings.js'
import { getPlatform } from '../constants/platforms.js'
import { getArcadeTitle } from '../utils/arcadeTitles.js'
import { hasVersionedThumbnail } from '../utils/format.js'
import { persistRoomJoinHandoff } from '../utils/roomTicket.js'
import CreateRoomDialog from '../components/CreateRoomDialog.vue'
import JoinRoomDialog from '../components/JoinRoomDialog.vue'
import EditRoomDialog from '../components/EditRoomDialog.vue'
import ShareCardDialog from '../components/ShareCardDialog.vue'

const router = useRouter()
const { isAuthed, user } = useAuth()
const { settings } = useSettings()
const dialog = useDialog()
const toast = useToast()

const PAGE_LIMIT = 60

const publicRooms = ref([])
const myRooms = ref([])
const publicPage = ref(1)
const hasMorePublic = ref(false)
const loading = ref(true)
const loadingMore = ref(false)
const loadError = ref('')
const guestDisabled = ref(false)

const showCreate = ref(false)
const showJoin = ref(false)
const pendingRoom = ref(null)
const editRoom = ref(null)
const quickMatching = ref(false)
const quickMatchNotice = ref('')
let noticeTimer = null
let loadEpoch = 0
let loadController = null

const showShareCard = ref(false)
const shareMode = ref('room')
const shareRoomCode = ref('')
const shareRoomName = ref('')
const shareHostUsername = ref('')
const shareHasPassword = ref(false)
const shareHasVacantP2 = ref(true)
const shareHostOnline = ref(true)
const shareRomId = ref(null)
const shareGameTitle = ref('')
const shareGameTitleEn = ref('')
const sharePlatform = ref('arcade')
const shareThumbnailUrl = ref('')
const sharePreviewBlob = ref(null)

const guestPlayEnabled = computed(() => (
  settings?.value?.guestPlayEnabled === true || settings?.value?.guestPlayEnabled === '1'
))
const guestBlocked = computed(() => !isAuthed.value && (guestDisabled.value || !guestPlayEnabled.value))

const myOpenRooms = computed(() => myRooms.value.filter((r) => !r.closedAt))

function mapListError(err) {
  const code = err?.code || err?.data?.code || ''
  if (code === 'rate_limited' || err?.status === 429) return '请求过于频繁，请稍后再试'
  if (code === 'timeout') return '请求超时，请检查网络后重试'
  if (code === 'network_error' || err?.status === 0) return '网络连接失败，请检查网络后重试'
  return err?.message || '加载房间列表失败，请稍后重试'
}

async function load() {
  if (loadController) {
    loadController.abort()
    loadController = null
  }
  const epoch = ++loadEpoch
  const controller = typeof AbortController === 'function' ? new AbortController() : null
  loadController = controller
  const opts = controller ? { signal: controller.signal } : undefined

  loading.value = true
  loadError.value = ''
  guestDisabled.value = false
  publicPage.value = 1
  hasMorePublic.value = false

  try {
    const pubPromise = api.roomsPublic({ page: 1, limit: PAGE_LIMIT }, opts)
    const minePromise = isAuthed.value
      ? api.roomsMine({ page: 1, limit: PAGE_LIMIT }, opts).catch(() => ({ rooms: [] }))
      : Promise.resolve({ rooms: [] })

    const [pubRes, mineRes] = await Promise.all([pubPromise, minePromise])
    if (epoch !== loadEpoch) return
    publicRooms.value = Array.isArray(pubRes?.rooms) ? pubRes.rooms : []
    hasMorePublic.value = Boolean(pubRes?.hasMore)
    myRooms.value = isAuthed.value && Array.isArray(mineRes?.rooms) ? mineRes.rooms : []
  } catch (err) {
    if (epoch !== loadEpoch || err?.aborted) return
    publicRooms.value = []
    if (err?.code === 'guest_play_disabled') {
      guestDisabled.value = true
    } else {
      loadError.value = mapListError(err)
    }
  } finally {
    if (epoch === loadEpoch) {
      loading.value = false
      loadController = null
    }
  }
}

async function loadMorePublic() {
  if (loadingMore.value || !hasMorePublic.value) return
  const epoch = loadEpoch
  const nextPage = publicPage.value + 1
  loadingMore.value = true
  try {
    const res = await api.roomsPublic({ page: nextPage, limit: PAGE_LIMIT })
    if (epoch !== loadEpoch) return
    const incoming = Array.isArray(res?.rooms) ? res.rooms : []
    const existingIds = new Set(publicRooms.value.map((r) => r.id))
    publicRooms.value = [...publicRooms.value, ...incoming.filter((r) => !existingIds.has(r.id))]
    publicPage.value = nextPage
    hasMorePublic.value = Boolean(res?.hasMore)
  } catch (err) {
    if (epoch !== loadEpoch) return
    toast.error(mapListError(err))
  } finally {
    loadingMore.value = false
  }
}

onMounted(load)

watch(
  () => Boolean(isAuthed?.value),
  (authed) => {
    if (!authed) {
      myRooms.value = []
      showCreate.value = false
      editRoom.value = null
    }
    load()
  },
)

function roomActionLabel(r) {
  if (r.hostOnline === false) return '进入等待'
  if (r.allowPlay === false) return '进入观战'
  if (r.hasVacantP2 !== false) return '加入当 2P'
  return '进入观战'
}

function pickRoom(r) {
  if (r.hasPassword) pendingRoom.value = r
  else router.push(`/play/${r.romId}?room=${r.code}`)
}

function resume(r) {
  router.push(`/play/${r.romId}?room=${r.code}`)
}

function showNotice(msg) {
  quickMatchNotice.value = msg
  if (noticeTimer) clearTimeout(noticeTimer)
  noticeTimer = setTimeout(() => {
    quickMatchNotice.value = ''
    noticeTimer = null
  }, 4000)
}

async function onQuickMatch() {
  if (quickMatching.value) return
  quickMatchNotice.value = ''
  if (typeof api?.roomQuickMatch !== 'function') {
    const candidate = publicRooms.value.find(
      (r) => r && r.hostOnline !== false && r.allowPlay !== false && r.hasVacantP2 !== false && !r.hasPassword,
    )
    if (candidate?.code) router.push(`/join/${encodeURIComponent(candidate.code)}`)
    else showNotice('当前暂无在线缺 2P 的公开房间，创建一间邀好友一起玩吧')
    return
  }
  quickMatching.value = true
  try {
    const res = await api.roomQuickMatch()
    const matched = res?.room || res
    const matchedCode = String(matched?.code || '').trim().toUpperCase()
    if (matched?.romId != null && matchedCode && res?.ticket) {
      persistRoomJoinHandoff(matchedCode, {
        room: matched,
        ticket: res.ticket,
        reserveToken: res.reserveToken || '',
      })
      router.push(`/play/${matched.romId}?room=${encodeURIComponent(matchedCode)}`)
    } else if (matchedCode) {
      router.push(`/join/${encodeURIComponent(matchedCode)}`)
    } else {
      showNotice('当前暂无在线缺 2P 的公开房间，创建一间邀好友一起玩吧')
    }
  } catch (err) {
    const code = err?.code || err?.data?.code || ''
    if (code === 'no_vacant_room' || err?.status === 404) {
      showNotice('当前暂无在线缺 2P 的公开房间，创建一间邀好友一起玩吧')
    } else if (code === 'guest_play_disabled') {
      guestDisabled.value = true
      showNotice('请先登录后再快速加入房间')
    } else if (code === 'netplay_disabled') {
      showNotice('管理员已关闭联机功能')
    } else if (code === 'rate_limited' || err?.status === 429) {
      showNotice('操作太频繁啦，请稍等一会儿再试')
    } else if (code === 'timeout') {
      showNotice('请求超时，请检查网络后重试')
    } else if (code === 'network_error' || err?.status === 0) {
      showNotice('网络连接失败，请检查网络后重试')
    } else {
      showNotice(err?.message || '快速匹配失败，请稍后重试')
    }
  } finally {
    quickMatching.value = false
  }
}


function openRoomShare(r) {
  if (!r) return
  const t = roomTitle(r)
  const rawThumb = r.romThumbnailUrl || r.thumbnailUrl || ''
  shareMode.value = 'room'
  shareRoomCode.value = r.code || ''
  shareRoomName.value = r.name || ''
  shareHostUsername.value = r.hostUsername || user?.value?.username || ''
  shareHasPassword.value = Boolean(r.hasPassword)
  shareHostOnline.value = r.hostOnline !== false
  shareHasVacantP2.value = r.hostOnline !== false && r.allowPlay !== false && r.hasVacantP2 !== false
  shareRomId.value = r.romId ?? null
  shareGameTitle.value = t?.titleZh || r.romTitle || ''
  shareGameTitleEn.value = t?.showEnglish ? t.titleEn : ''
  sharePlatform.value = r.romPlatform || 'arcade'
  shareThumbnailUrl.value = hasVersionedThumbnail(rawThumb) ? rawThumb : ''
  sharePreviewBlob.value = null
  showShareCard.value = true
}

onBeforeUnmount(() => {
  loadEpoch += 1
  if (loadController) loadController.abort()
  if (noticeTimer) clearTimeout(noticeTimer)
})

async function closeRoom(r) {
  const ok = await dialog.confirm({
    title: '关闭房间',
    message: `确定关闭房间「${r.name}」吗？房间内的其他玩家会被移出，且该房间码将失效。`,
    confirmText: '关闭房间',
    cancelText: '取消',
    danger: true,
  })
  if (!ok) return
  try {
    await api.roomClose(r.code)
    myRooms.value = myRooms.value.filter((x) => x.code !== r.code)
    publicRooms.value = publicRooms.value.filter((x) => x.code !== r.code)
    toast.success('房间已关闭')
  } catch (err) {
    toast.error(err?.message || '关闭房间失败，请重试')
  }
}

function onCreated(room) {
  showCreate.value = false
  myRooms.value = [room, ...myRooms.value]
  if (room.isPublic) publicRooms.value = [room, ...publicRooms.value]
  router.push(`/play/${room.romId}?room=${room.code}`)
}

function onJoined(room) {
  showJoin.value = false
  pendingRoom.value = null
  router.push(`/play/${room.romId}?room=${room.code}`)
}

function onEdited(room) {
  editRoom.value = null
  const i = myRooms.value.findIndex((r) => r.id === room.id)
  if (i !== -1) myRooms.value[i] = { ...myRooms.value[i], ...room }
  const j = publicRooms.value.findIndex((r) => r.id === room.id)
  if (j !== -1) {
    if (room.isPublic) publicRooms.value[j] = { ...publicRooms.value[j], ...room }
    else publicRooms.value.splice(j, 1)
  } else if (room.isPublic) publicRooms.value = [room, ...publicRooms.value]
}

function platformColor(p) { return getPlatform(p).color }
function platformLabel(p) { return getPlatform(p).shortLabel }
function roomTitle(room) {
  const loc = room?.romLocalizedTitle || room?.localizedTitle
  if (loc && (loc.zh || loc.en)) {
    const titleZh = String(loc.zh || room?.romTitle || '').trim() || '未命名游戏'
    const titleEn = String(loc.en || room?.romOriginalTitle || room?.romTitle || '').trim()
    return {
      titleZh,
      titleEn,
      showEnglish: Boolean(titleEn && titleEn !== titleZh),
    }
  }
  return getArcadeTitle({
    localizedTitle: room?.localizedTitle || room?.romLocalizedTitle || null,
    coreName: room?.romCoreName || room?.coreName,
    setName: room?.romSetName || room?.setName,
    setNameNormalized: room?.romSetName || room?.romSetNameNormalized || room?.setNameNormalized || room?.setName,
    title: room?.romTitle,
    originalTitle: room?.romOriginalTitle || room?.originalTitle || room?.romTitle,
    versionLabel: room?.romVersionLabel,
    variantKind: room?.romVariantKind,
    platform: room?.romPlatform,
  })
}
</script>

<style scoped>
.rooms-page { padding-bottom: 60px; }

.btn-quick-match {
  color: var(--success-text, var(--success));
  border-color: color-mix(in srgb, var(--success) 42%, var(--border-strong));
  background: color-mix(in srgb, var(--success) 10%, var(--bg-1));
  font-weight: 600;
}
.btn-quick-match:hover:not(:disabled) {
  background: color-mix(in srgb, var(--success) 18%, var(--bg-1));
  border-color: var(--success-text, var(--success));
}

.quick-match-notice {
  margin: -10px 0 20px;
  padding: 10px 14px;
  border-radius: var(--r-md);
  background: var(--accent-soft);
  border: 1px solid var(--accent-ring);
  color: var(--text-primary);
  font-size: 13px;
}

.badge-vacant-p2 {
  font-weight: 650;
}

.section { margin-bottom: 32px; }
.section-title {
  font-size: 14px;
  font-weight: 600;
  color: var(--text-primary);
  margin: 0 0 12px;
}

.list { display: flex; flex-direction: column; gap: 0; }
.row {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 14px 16px;
  background: var(--bg-1);
  border: 1px solid var(--border);
  border-bottom-width: 0;
  cursor: pointer;
  transition: background var(--t-fast);
  min-width: 0;
}
.row:first-child { border-radius: var(--r-md) var(--r-md) 0 0; }
.row:last-child { border-radius: 0 0 var(--r-md) var(--r-md); border-bottom-width: 1px; }
.row:only-child { border-radius: var(--r-md); }
.row:hover { background: var(--bg-3); }
.row.offline { opacity: 0.9; }
.row.is-mine { border-left: 3px solid var(--accent); }

.row-main { flex: 1; min-width: 0; }
.row-title {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 4px;
  flex-wrap: wrap;
}
.name {
  font-size: 14px;
  font-weight: 600;
  color: var(--text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: min(100%, 280px);
}
.dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  display: inline-block;
}
.dot.on { background: var(--success-text, var(--success)); }
.dot.off { background: var(--text-tertiary); }

.row-meta {
  display: flex;
  gap: 8px 14px;
  align-items: center;
  font-size: 12px;
  color: var(--text-secondary);
  flex-wrap: wrap;
  min-width: 0;
}
.meta-item {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  max-width: 100%;
  flex-wrap: wrap;
}
.meta-plat {
  font-weight: 600;
  color: var(--text-secondary);
  white-space: nowrap;
}
.meta-sep,
.meta-ver {
  color: var(--text-tertiary);
}
.room-game-title-wrap {
  display: inline-flex;
  flex-direction: column;
  align-items: flex-start;
  min-width: 0;
  max-width: min(48vw, 360px);
  line-height: 1.25;
}
.room-game-title {
  color: var(--text-primary);
  font-weight: 500;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 100%;
}
.room-game-title-en {
  color: var(--text-secondary);
  font-size: 11px;
  line-height: 1.2;
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.pc-dot { width: 8px; height: 8px; border-radius: 2px; flex-shrink: 0; }
.meta-code {
  font-family: var(--font-mono);
  font-size: 12px;
  padding: 1px 6px;
  border-radius: 3px;
  background: var(--bg-2);
  color: var(--text-primary);
  letter-spacing: 0.05em;
}

.row-actions {
  display: flex;
  gap: 6px;
  flex-shrink: 0;
  flex-wrap: wrap;
}

.load-more-wrap {
  margin-top: 16px;
  display: flex;
  justify-content: center;
}

.state {
  padding: 24px;
  text-align: center;
  color: var(--text-secondary);
  font-size: 13px;
}
.spinner {
  display: inline-block;
  width: 14px;
  height: 14px;
  margin-right: 6px;
  border-radius: 50%;
  border: 2px solid var(--border-strong);
  border-top-color: var(--accent);
  animation: spin 0.7s linear infinite;
  vertical-align: -3px;
}
@keyframes spin { to { transform: rotate(360deg); } }

@media (max-width: 600px) {
  .page-head { flex-direction: column; align-items: stretch; }
  .page-head-actions { flex-direction: row; gap: 8px; flex-wrap: wrap; }
  .row { flex-direction: column; align-items: stretch; padding: 12px; }
  .row-actions { justify-content: flex-start; }
  .room-game-title-wrap { max-width: 100%; }
  .meta-item { width: 100%; }
}

@media (max-width: 768px), (pointer: coarse) {
  .rooms-page .btn,
  .rooms-page .btn-sm {
    min-height: 44px;
    padding-left: 12px;
    padding-right: 12px;
  }
}
</style>
