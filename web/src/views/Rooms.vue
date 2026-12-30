<template>
  <div class="rooms-page container">
    <header class="page-head">
      <div>
        <h1 class="page-title">对战大厅</h1>
        <p class="page-sub">和朋友一起开房联机，支持全平台主机和街机 · 游客可直接围观公开房间</p>
      </div>
      <div class="page-head-actions">
        <button
          type="button"
          class="btn btn-quick-match"
          data-testid="rooms-quick-match-btn"
          :disabled="quickMatching"
          @click="onQuickMatch"
        >
          {{ quickMatching ? '匹配中…' : '⚡ 快速加入缺 2P 房间' }}
        </button>
        <button class="btn" @click="showJoin = true">输入房间码</button>
        <button v-if="isAuthed" class="btn btn-primary" @click="showCreate = true">新建房间</button>
        <router-link v-else to="/auth" class="btn btn-primary">登录后创建</router-link>
      </div>
    </header>

    <p v-if="quickMatchNotice" class="quick-match-notice" role="status" data-testid="rooms-quick-match-notice">
      {{ quickMatchNotice }}
    </p>

    <section v-if="isAuthed && myOpenRooms.length" class="section">
      <h2 class="section-title">我主持的</h2>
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
              <span class="badge badge-warn">主持</span>
              <span v-if="r.hasPassword" class="badge">需密码</span>
              <span class="badge" :class="r.isPublic ? 'badge-success' : ''">
                {{ r.isPublic ? '公开' : '私密' }}
              </span>
              <span v-if="r.allowPlay === false" class="badge">仅观战</span>
              <span
                v-else-if="r.hasVacantP2 !== false"
                class="badge badge-success badge-vacant-p2"
                data-testid="vacant-p2-badge"
              >缺 2P · 来一起玩</span>
              <span v-else class="badge">2P 已满 · 可围观</span>
              <span v-if="r.onlineCount > 0" class="badge">{{ r.onlineCount }} 人在线</span>
            </div>
            <div class="row-meta">
              <span class="meta-item">
                <span class="pc-dot" :style="{ background: platformColor(r.romPlatform) }"></span>
                <span>{{ platformLabel(r.romPlatform) }} ·</span>
                <span class="room-game-title-wrap">
                  <span class="room-game-title">{{ roomTitle(r).titleZh }}</span>
                  <span v-if="roomTitle(r).showEnglish" class="room-game-title-en">{{ roomTitle(r).titleEn }}</span>
                </span>
                <span>· {{ r.romVersionLabel || '原版' }} · {{ r.romCoreName || r.coreName }}</span>
              </span>
              <code class="meta-code">{{ r.code }}</code>
            </div>
          </div>
          <div class="row-actions" @click.stop>
            <button class="btn btn-sm btn-primary" @click="resume(r)">进入</button>
            <button type="button" class="btn btn-sm" data-testid="room-row-share-btn" @click.stop="openRoomShare(r)">分享</button>
            <button class="btn btn-sm" @click="editRoom = r">编辑</button>
            <button class="btn btn-sm btn-danger" @click="closeRoom(r)">关闭</button>
          </div>
        </article>
      </div>
    </section>

    <section class="section">
      <h2 class="section-title">公开房间</h2>

      <div v-if="loading" class="state">
        <span class="spinner"></span> 加载中…
      </div>
      <div v-else-if="!publicRooms.length" class="empty-state">
        <h3>还没有公开房间</h3>
        <p>第一个创建房间的就是你啦</p>
      </div>
      <div v-else class="list">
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
                <span class="dot" :class="{ on: r.hostOnline, off: r.hostOnline === false }"></span>
                {{ r.hostOnline === false ? '等待房主' : '在线' }}
              </span>
              <span v-if="r.allowPlay === false" class="badge">仅观战</span>
              <span
                v-else-if="r.hasVacantP2 !== false"
                class="badge badge-success badge-vacant-p2"
                data-testid="vacant-p2-badge"
              >缺 2P · 来一起玩</span>
              <span v-else class="badge">2P 已满 · 可围观</span>
              <span v-if="r.onlineCount > 0" class="badge">{{ r.onlineCount }} 人在线</span>
              <span v-if="r.hasPassword" class="badge">需密码</span>
            </div>
            <div class="row-meta">
              <span class="meta-item">
                <span class="pc-dot" :style="{ background: platformColor(r.romPlatform) }"></span>
                <span>{{ platformLabel(r.romPlatform) }} ·</span>
                <span class="room-game-title-wrap">
                  <span class="room-game-title">{{ roomTitle(r).titleZh }}</span>
                  <span v-if="roomTitle(r).showEnglish" class="room-game-title-en">{{ roomTitle(r).titleEn }}</span>
                </span>
                <span>· {{ r.romVersionLabel || '原版' }} · {{ r.romCoreName || r.coreName }}</span>
              </span>
              <span class="meta-item">@{{ r.hostUsername }}</span>
              <code class="meta-code">{{ r.code }}</code>
            </div>
          </div>
          <div class="row-actions">
            <button type="button" class="btn btn-sm" data-testid="room-row-share-btn" @click.stop="openRoomShare(r)">
              分享
            </button>
            <button class="btn btn-sm btn-primary">
              {{ isAuthed ? '加入' : '围观' }}
            </button>
          </div>
        </article>
      </div>
    </section>

    <CreateRoomDialog v-if="showCreate" @close="showCreate = false" @created="onCreated" />
    <JoinRoomDialog v-if="showJoin || pendingRoom" :room="pendingRoom" @close="showJoin = false; pendingRoom = null" @joined="onJoined" />
    <EditRoomDialog v-if="editRoom" :room="editRoom" @close="editRoom = null" @updated="onEdited" />
    <ShareCardDialog
      :open="showShareCard"
      :mode="shareMode"
      :room-code="shareRoomCode"
      :room-name="shareRoomName"
      :host-username="shareHostUsername"
      :has-password="shareHasPassword"
      :has-vacant-p2="shareHasVacantP2"
      :rom-id="shareRomId"
      :game-title="shareGameTitle"
      :game-title-en="shareGameTitleEn"
      :platform="sharePlatform"
      :thumbnail-url="shareThumbnailUrl"
      :live-preview-blob="sharePreviewBlob"
      @close="showShareCard = false"
    />
  </div>
</template>

<script setup>
import { ref, computed, onMounted, onBeforeUnmount } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../api/client.js'
import { useAuth } from '../composables/useAuth.js'
import { getPlatform } from '../constants/platforms.js'
import { getArcadeTitle } from '../utils/arcadeTitles.js'
import CreateRoomDialog from '../components/CreateRoomDialog.vue'
import JoinRoomDialog from '../components/JoinRoomDialog.vue'
import EditRoomDialog from '../components/EditRoomDialog.vue'
import ShareCardDialog from '../components/ShareCardDialog.vue'

const router = useRouter()
const { isAuthed, user } = useAuth()

const publicRooms = ref([])
const myRooms = ref([])
const loading = ref(true)
const showCreate = ref(false)
const showJoin = ref(false)
const pendingRoom = ref(null)
const editRoom = ref(null)
const quickMatching = ref(false)
const quickMatchNotice = ref('')
let noticeTimer = null

const showShareCard = ref(false)
const shareMode = ref('room')
const shareRoomCode = ref('')
const shareRoomName = ref('')
const shareHostUsername = ref('')
const shareHasPassword = ref(false)
const shareHasVacantP2 = ref(true)
const shareRomId = ref(null)
const shareGameTitle = ref('')
const shareGameTitleEn = ref('')
const sharePlatform = ref('arcade')
const shareThumbnailUrl = ref('')
const sharePreviewBlob = ref(null)

const myOpenRooms = computed(() => myRooms.value.filter((r) => !r.closedAt))

async function load() {
  loading.value = true
  try {
    publicRooms.value = (await api.roomsPublic()).rooms
    if (isAuthed.value) {
      myRooms.value = (await api.roomsMine().catch(() => ({ rooms: [] }))).rooms
    }
  } catch { publicRooms.value = [] }
  finally { loading.value = false }
}
onMounted(load)

function pickRoom(r) {
  if (r.hasPassword) pendingRoom.value = r
  else router.push(`/play/${r.romId}?room=${r.code}`)
}
function resume(r) { router.push(`/play/${r.romId}?room=${r.code}`) }

function showNotice(msg) {
  quickMatchNotice.value = msg
  if (noticeTimer) clearTimeout(noticeTimer)
  noticeTimer = setTimeout(() => {
    quickMatchNotice.value = ''
    noticeTimer = null
  }, 3600)
}

async function onQuickMatch() {
  if (quickMatching.value) return
  quickMatchNotice.value = ''
  if (typeof api?.roomQuickMatch !== 'function') {
    const candidate = publicRooms.value.find(
      (r) => r && r.allowPlay !== false && r.hasVacantP2 !== false && !r.hasPassword,
    )
    if (candidate?.code) router.push(`/join/${encodeURIComponent(candidate.code)}`)
    else showNotice('暂无空位公开房，新建一间邀好友一起玩吧')
    return
  }
  quickMatching.value = true
  try {
    const res = await api.roomQuickMatch()
    const matchedCode = res?.room?.code || res?.code
    if (matchedCode) {
      router.push(`/join/${encodeURIComponent(String(matchedCode).trim().toUpperCase())}`)
    } else {
      showNotice('暂无空位公开房，新建一间邀好友一起玩吧')
    }
  } catch {
    showNotice('暂无空位公开房，新建一间邀好友一起玩吧')
  } finally {
    quickMatching.value = false
  }
}

function openRoomShare(r) {
  if (!r) return
  const t = roomTitle(r)
  shareMode.value = 'room'
  shareRoomCode.value = r.code || ''
  shareRoomName.value = r.name || ''
  shareHostUsername.value = r.hostUsername || user?.value?.username || ''
  shareHasPassword.value = Boolean(r.hasPassword)
  shareHasVacantP2.value = r.allowPlay !== false && r.hasVacantP2 !== false
  shareRomId.value = r.romId ?? null
  shareGameTitle.value = t?.titleZh || r.romTitle || ''
  shareGameTitleEn.value = t?.showEnglish ? t.titleEn : ''
  sharePlatform.value = r.romPlatform || 'arcade'
  shareThumbnailUrl.value =
    r.romThumbnailUrl || r.thumbnailUrl || (r.romId ? `/api/roms/${r.romId}/thumbnail` : '')
  sharePreviewBlob.value = null
  showShareCard.value = true
}

onBeforeUnmount(() => {
  if (noticeTimer) clearTimeout(noticeTimer)
})
async function closeRoom(r) {
  if (!confirm(`关闭房间 "${r.name}"？已连接的玩家会被踢出。`)) return
  try {
    await api.roomClose(r.code)
    myRooms.value = myRooms.value.filter((x) => x.code !== r.code)
    publicRooms.value = publicRooms.value.filter((x) => x.code !== r.code)
  } catch (err) { alert(err?.message || '关闭失败') }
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
  color: var(--success, #16a34a);
  border-color: color-mix(in srgb, var(--success, #16a34a) 38%, var(--border));
  background: color-mix(in srgb, var(--success, #16a34a) 10%, var(--bg-1));
  font-weight: 600;
}
.btn-quick-match:hover:not(:disabled) {
  background: color-mix(in srgb, var(--success, #16a34a) 18%, var(--bg-1));
  border-color: color-mix(in srgb, var(--success, #16a34a) 55%, var(--border));
}

.quick-match-notice {
  margin: -10px 0 20px;
  padding: 10px 14px;
  border-radius: var(--r-md);
  background: color-mix(in srgb, var(--accent) 10%, var(--bg-1));
  border: 1px solid color-mix(in srgb, var(--accent) 28%, var(--border));
  color: var(--text-secondary);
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
}
.row:first-child { border-radius: var(--r-md) var(--r-md) 0 0; }
.row:last-child { border-radius: 0 0 var(--r-md) var(--r-md); border-bottom-width: 1px; }
.row:only-child { border-radius: var(--r-md); }
.row:hover { background: var(--bg-3); }
.row.offline { opacity: 0.85; }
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
  max-width: 280px;
}
.dot {
  width: 6px; height: 6px;
  border-radius: 50%;
  display: inline-block;
}
.dot.on  { background: var(--success); }
.dot.off { background: var(--text-quaternary); }

.row-meta {
  display: flex;
  gap: 14px;
  align-items: center;
  font-size: 12px;
  color: var(--text-tertiary);
  flex-wrap: wrap;
}
.meta-item { display: inline-flex; align-items: center; gap: 6px; }
.room-game-title-wrap {
  display: inline-flex;
  flex-direction: column;
  align-items: flex-start;
  min-width: 0;
  max-width: min(42vw, 360px);
  line-height: 1.25;
}
.room-game-title {
  color: var(--text-secondary);
  font-weight: 500;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 100%;
}
.room-game-title-en {
  color: var(--text-tertiary);
  opacity: 0.58;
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
  color: var(--text-secondary);
  letter-spacing: 0.05em;
}

.row-actions { display: flex; gap: 6px; flex-shrink: 0; }

.state {
  padding: 24px;
  text-align: center;
  color: var(--text-tertiary);
  font-size: 13px;
}
.spinner {
  display: inline-block;
  width: 14px; height: 14px;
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
  .page-head-actions { flex-direction: row; gap: 8px; }
  .row { flex-direction: column; align-items: stretch; }
  .row-actions { justify-content: flex-start; }
  .room-game-title-wrap { max-width: min(72vw, 360px); }
}
</style>
