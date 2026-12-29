<template>
  <Teleport to="body">
    <div
      v-if="open"
      class="mask"
      data-testid="share-card-dialog"
      @click.self="emit('close')"
    >
      <div
        class="dialog"
        role="dialog"
        aria-modal="true"
        :aria-label="isRoomMode ? '联机邀请卡' : '游戏分享卡'"
      >
        <header class="dh">
          <div class="dh-title-wrap">
            <h3>{{ isRoomMode ? '联机邀请卡' : '游戏分享卡' }}</h3>
            <span class="dh-sub">{{ isRoomMode ? '发给微信 / QQ 好友，点链接或扫码直接进房一起玩' : '分享童年经典，打开浏览器就能直接玩' }}</span>
          </div>
          <button
            type="button"
            class="btn btn-ghost btn-icon btn-sm"
            aria-label="关闭"
            @click="emit('close')"
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round"><path d="M18 6 6 18M6 6l12 12"/></svg>
          </button>
        </header>

        <!-- Visual Arcade Share Card Preview -->
        <section class="preview-card" :style="{ '--plat-color': platformInfo.color || '#6366F1' }">
          <div class="preview-accent-bar"></div>
          <div class="preview-body">
            <!-- Cover / Live Screenshot / Fallback -->
            <div class="preview-cover">
              <img
                v-if="activeCoverUrl"
                :src="activeCoverUrl"
                :alt="displayTitle"
                class="cover-img"
                @error="onCoverError"
              />
              <div v-else class="cover-fallback">
                <div class="fallback-pad" aria-hidden="true">
                  <span class="dpad">+</span>
                  <span class="ab-dots"><i></i><i></i></span>
                </div>
                <span class="fallback-plat mono">{{ platformInfo.shortLabel }}</span>
                <span class="fallback-name">{{ displayTitle }}</span>
              </div>
            </div>

            <!-- Main Co-op / Game Info -->
            <div class="preview-info">
              <div class="preview-kicker">
                <span class="kicker-tag">{{ isRoomMode ? '联机邀请卡 · 一起来玩' : '游戏分享卡' }}</span>
                <span class="kicker-dot">·</span>
                <span class="kicker-brand">{{ siteTitle }}</span>
              </div>

              <div class="preview-badges">
                <span class="plat-pill">{{ platformInfo.shortLabel }}</span>
                <span
                  v-if="isRoomMode"
                  class="status-pill"
                  :class="hasVacantP2 ? 'status-pill--vacant' : 'status-pill--active'"
                >
                  {{ hasVacantP2 ? '缺 2P · 来一起玩' : '同房游玩中' }}
                </span>
                <span v-else class="status-pill status-pill--active">浏览器即点即玩</span>
                <span v-if="isRoomMode && hasPassword" class="status-pill status-pill--pw">需密码</span>
              </div>

              <div class="preview-titles">
                <h4 class="game-title">{{ displayTitle }}</h4>
                <p v-if="showEnglishTitle" class="game-title-en">{{ gameTitleEn }}</p>
              </div>

              <div v-if="hostUsername || roomName" class="preview-meta">
                <span v-if="hostUsername" class="host-tag">@{{ hostUsername }}</span>
                <span v-if="hostUsername && roomName && roomName !== displayTitle" class="meta-sep">·</span>
                <span v-if="roomName && roomName !== displayTitle" class="room-label">{{ roomName }}</span>
              </div>

              <div v-if="isRoomMode && normalizedRoomCode" class="room-code-box">
                <span class="rc-label">房间码</span>
                <strong class="rc-value mono">{{ normalizedRoomCode }}</strong>
              </div>
              <div v-else class="rom-hint-box">
                <span>免装客户端 · 支持键盘 / 手柄 / 触屏</span>
              </div>
            </div>

            <!-- Inline Scannable QR -->
            <div class="preview-qr-col">
              <div
                class="qr-box"
                data-testid="share-card-qr"
                v-html="qrSvg"
              ></div>
              <div class="qr-caption">
                {{ isRoomMode ? '微信 / 手机扫码直接进房' : '微信 / 手机扫码即刻开玩' }}
              </div>
            </div>
          </div>
        </section>

        <!-- Invite Slogan Preview -->
        <div class="slogan-box">
          <div class="slogan-text">{{ slogan }}</div>
        </div>

        <!-- Copy / Save Feedback -->
        <div v-if="feedbackText" class="feedback-banner" role="status">
          {{ feedbackText }}
        </div>

        <!-- Action Buttons -->
        <footer class="actions">
          <button
            type="button"
            class="btn btn-primary action-main"
            data-testid="copy-share-slogan"
            @click="onCopySlogan"
          >
            {{ isRoomMode ? '复制联机口令' : '复制分享口令' }}
          </button>
          <button
            type="button"
            class="btn action-sub"
            data-testid="download-share-image"
            :disabled="savingImage"
            @click="onDownloadImage"
          >
            {{ savingImage ? '生成图片中…' : '保存分享卡图片' }}
          </button>
          <button
            type="button"
            class="btn btn-ghost action-link"
            data-testid="copy-share-link"
            @click="onCopyLink"
          >
            仅复制链接
          </button>
        </footer>
      </div>
    </div>
  </Teleport>
</template>

<script setup>
import { ref, computed, watch, onMounted, onBeforeUnmount } from 'vue'
import { getPlatform } from '../constants/platforms.js'
import { useSettings } from '../composables/useSettings.js'
import {
  buildShareUrl,
  buildShareSlogan,
  generateQrSvg,
  renderShareCardPngBlob,
} from '../utils/shareCardCanvas.js'

const props = defineProps({
  open: { type: Boolean, default: false },
  mode: { type: String, default: 'room' }, // 'room' | 'rom'
  roomCode: { type: String, default: '' },
  roomName: { type: String, default: '' },
  hostUsername: { type: String, default: '' },
  hasPassword: { type: Boolean, default: false },
  hasVacantP2: { type: Boolean, default: true },
  romId: { type: [Number, String], default: null },
  gameTitle: { type: String, default: '' },
  gameTitleEn: { type: String, default: '' },
  platform: { type: String, default: '' },
  thumbnailUrl: { type: String, default: '' },
  livePreviewBlob: { type: Object, default: null },
})

const emit = defineEmits(['close'])

const { settings } = useSettings()
const siteTitle = computed(() => settings.value?.siteTitle || '像素游戏厅')

const isRoomMode = computed(() => props.mode === 'room')
const normalizedRoomCode = computed(() => String(props.roomCode || '').trim().toUpperCase())
const platformInfo = computed(() => getPlatform(props.platform || 'arcade'))

const displayTitle = computed(() => {
  const t = String(props.gameTitle || '').trim()
  if (t) return t
  return isRoomMode.value ? '经典游戏' : '怀旧游戏'
})

const showEnglishTitle = computed(() => {
  const en = String(props.gameTitleEn || '').trim()
  return Boolean(en && en !== displayTitle.value)
})

const shareUrl = computed(() =>
  buildShareUrl({
    origin: typeof window !== 'undefined' ? window.location?.origin : '',
    mode: props.mode,
    roomCode: normalizedRoomCode.value,
    romId: props.romId,
  }),
)

const slogan = computed(() =>
  buildShareSlogan({
    mode: props.mode,
    gameTitle: props.gameTitle,
    roomCode: normalizedRoomCode.value,
    hasPassword: props.hasPassword,
    shareUrl: shareUrl.value,
    siteTitle: siteTitle.value,
  }),
)

const qrSvg = computed(() => generateQrSvg(shareUrl.value))

const liveBlobUrl = ref('')
const coverFailed = ref(false)
const feedbackText = ref('')
const savingImage = ref(false)
let feedbackTimer = null

function revokeLiveBlobUrl() {
  if (liveBlobUrl.value && typeof URL !== 'undefined' && typeof URL.revokeObjectURL === 'function') {
    try { URL.revokeObjectURL(liveBlobUrl.value) } catch {}
  }
  liveBlobUrl.value = ''
}

watch(
  () => [props.open, props.livePreviewBlob, props.thumbnailUrl],
  ([isOpen, blob]) => {
    revokeLiveBlobUrl()
    coverFailed.value = false
    if (!isOpen) {
      feedbackText.value = ''
      return
    }
    if (
      blob &&
      typeof Blob !== 'undefined' &&
      blob instanceof Blob &&
      typeof URL !== 'undefined' &&
      typeof URL.createObjectURL === 'function'
    ) {
      try {
        liveBlobUrl.value = URL.createObjectURL(blob)
      } catch {
        liveBlobUrl.value = ''
      }
    }
  },
  { immediate: true },
)

const activeCoverUrl = computed(() => {
  if (coverFailed.value) return ''
  return liveBlobUrl.value || String(props.thumbnailUrl || '').trim()
})

function onCoverError() {
  if (liveBlobUrl.value && props.thumbnailUrl) {
    revokeLiveBlobUrl()
    return
  }
  coverFailed.value = true
}

function showFeedback(msg) {
  feedbackText.value = msg
  if (feedbackTimer) clearTimeout(feedbackTimer)
  feedbackTimer = setTimeout(() => {
    feedbackText.value = ''
  }, 3200)
}

async function writeClipboardText(text) {
  if (typeof navigator !== 'undefined' && typeof navigator.clipboard?.writeText === 'function') {
    await navigator.clipboard.writeText(text)
    return true
  }
  if (typeof document !== 'undefined') {
    const ta = document.createElement('textarea')
    ta.value = text
    ta.setAttribute('readonly', '')
    ta.style.position = 'fixed'
    ta.style.opacity = '0'
    document.body.appendChild(ta)
    ta.select()
    const ok = typeof document.execCommand === 'function' ? document.execCommand('copy') : false
    document.body.removeChild(ta)
    return ok
  }
  return false
}

async function onCopySlogan() {
  try {
    await writeClipboardText(slogan.value)
    showFeedback('已复制口令！发给好友吧')
  } catch {
    showFeedback('复制失败，请手动长按复制上方口令')
  }
}

async function onCopyLink() {
  try {
    await writeClipboardText(shareUrl.value)
    showFeedback('已复制链接！发给好友吧')
  } catch {
    showFeedback('复制链接失败，请手动复制')
  }
}

async function onDownloadImage() {
  if (savingImage.value) return
  savingImage.value = true
  try {
    const blob = await renderShareCardPngBlob({
      mode: props.mode,
      siteTitle: siteTitle.value,
      gameTitle: displayTitle.value,
      gameTitleEn: props.gameTitleEn,
      platformLabel: platformInfo.value.shortLabel,
      platformColor: platformInfo.value.color,
      roomCode: normalizedRoomCode.value,
      hostUsername: props.hostUsername,
      hasVacantP2: props.hasVacantP2,
      hasPassword: props.hasPassword,
      shareUrl: shareUrl.value,
      coverImageSource: props.livePreviewBlob || props.thumbnailUrl || null,
    })

    const fileTag = isRoomMode.value && normalizedRoomCode.value
      ? normalizedRoomCode.value
      : `rom-${props.romId ?? 'share'}`
    const filename = `pixel-arcade-${fileTag}.png`

    if (
      typeof document !== 'undefined' &&
      typeof URL !== 'undefined' &&
      typeof URL.createObjectURL === 'function'
    ) {
      const objUrl = URL.createObjectURL(blob)
      const link = document.createElement('a')
      link.href = objUrl
      link.download = filename
      link.style.display = 'none'
      document.body.appendChild(link)
      link.click()
      document.body.removeChild(link)
      setTimeout(() => {
        try { URL.revokeObjectURL(objUrl) } catch {}
      }, 1000)
    }

    let copiedImage = false
    if (
      typeof ClipboardItem !== 'undefined' &&
      typeof navigator !== 'undefined' &&
      typeof navigator.clipboard?.write === 'function'
    ) {
      try {
        await navigator.clipboard.write([new ClipboardItem({ 'image/png': blob })])
        copiedImage = true
      } catch {}
    }

    showFeedback(
      copiedImage
        ? '已保存并复制分享卡图片！可直接粘贴发给好友'
        : '已保存分享卡图片！快发给好友一起玩吧',
    )
  } catch {
    showFeedback('生成分享卡图片失败，请稍后重试')
  } finally {
    savingImage.value = false
  }
}

function onKeydown(e) {
  if (props.open && e.key === 'Escape') {
    emit('close')
  }
}

onMounted(() => {
  if (typeof window !== 'undefined') {
    window.addEventListener('keydown', onKeydown)
  }
})

onBeforeUnmount(() => {
  if (typeof window !== 'undefined') {
    window.removeEventListener('keydown', onKeydown)
  }
  if (feedbackTimer) clearTimeout(feedbackTimer)
  revokeLiveBlobUrl()
})
</script>

<style scoped>
.mask {
  position: fixed;
  inset: 0;
  background: rgba(15, 23, 42, 0.48);
  backdrop-filter: blur(8px);
  -webkit-backdrop-filter: blur(8px);
  z-index: 360;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 16px;
  animation: fadeIn 0.18s var(--ease-out);
}
@keyframes fadeIn { from { opacity: 0; } to { opacity: 1; } }

.dialog {
  width: 100%;
  max-width: 600px;
  max-height: 92vh;
  overflow-y: auto;
  padding: 22px 24px;
  background: var(--bg-elevated, var(--bg-1));
  border: 1px solid var(--border);
  border-radius: var(--r-lg);
  box-shadow: var(--shadow-lg);
  display: flex;
  flex-direction: column;
  gap: 14px;
  animation: popIn 0.2s var(--ease-spring);
}
@keyframes popIn {
  from { opacity: 0; transform: scale(0.96); }
  to { opacity: 1; transform: scale(1); }
}

.dh {
  display: flex;
  justify-content: space-between;
  align-items: flex-start;
  gap: 12px;
}
.dh-title-wrap h3 {
  margin: 0;
  font-size: 17px;
  font-weight: 700;
  color: var(--text-primary);
}
.dh-sub {
  display: block;
  margin-top: 3px;
  font-size: 12px;
  color: var(--text-tertiary);
}

/* Sleek dark-slate arcade preview card matching the exported canvas card */
.preview-card {
  position: relative;
  border-radius: var(--r-md);
  background: linear-gradient(135deg, #090D16 0%, #111827 58%, #0F172A 100%);
  border: 1px solid rgba(148, 163, 184, 0.22);
  color: #F8FAFC;
  overflow: hidden;
  box-shadow: 0 12px 28px rgba(0, 0, 0, 0.28);
}
.preview-accent-bar {
  height: 4px;
  width: 100%;
  background: linear-gradient(90deg, var(--plat-color, #6366F1) 0%, #6366F1 55%, #22D3EE 100%);
}
.preview-body {
  display: grid;
  grid-template-columns: 124px minmax(0, 1fr) 118px;
  gap: 16px;
  padding: 16px;
  align-items: center;
}

.preview-cover {
  width: 124px;
  height: 176px;
  border-radius: 10px;
  overflow: hidden;
  background: #0B1120;
  border: 1px solid rgba(148, 163, 184, 0.24);
  flex-shrink: 0;
}
.cover-img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}
.cover-fallback {
  width: 100%;
  height: 100%;
  padding: 12px 10px;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 8px;
  text-align: center;
  background:
    radial-gradient(circle at 50% 32%, color-mix(in srgb, var(--plat-color, #6366F1) 32%, transparent), transparent 72%),
    repeating-linear-gradient(0deg, rgba(255,255,255,0.03) 0 2px, transparent 2px 6px),
    #0F172A;
}
.fallback-pad {
  display: inline-flex;
  align-items: center;
  gap: 10px;
  padding: 6px 12px;
  border-radius: 999px;
  background: rgba(15, 23, 42, 0.72);
  border: 1px solid rgba(148, 163, 184, 0.24);
}
.dpad {
  font-weight: 800;
  font-size: 16px;
  color: #E2E8F0;
  line-height: 1;
}
.ab-dots {
  display: inline-flex;
  gap: 4px;
}
.ab-dots i {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--plat-color, #6366F1);
  display: block;
}
.ab-dots i:last-child {
  background: #22D3EE;
  transform: translateY(-2px);
}
.fallback-plat {
  font-size: 11px;
  font-weight: 700;
  color: #94A3B8;
  letter-spacing: 0.06em;
}
.fallback-name {
  font-size: 12px;
  font-weight: 600;
  color: #F1F5F9;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
}

.preview-info {
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.preview-kicker {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  font-weight: 600;
  color: #A5B4FC;
  flex-wrap: wrap;
}
.kicker-dot,
.kicker-brand {
  color: #94A3B8;
  font-weight: 500;
}

.preview-badges {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.plat-pill,
.status-pill {
  display: inline-flex;
  align-items: center;
  padding: 2px 8px;
  border-radius: 999px;
  font-size: 11px;
  font-weight: 600;
  line-height: 18px;
}
.plat-pill {
  background: color-mix(in srgb, var(--plat-color, #6366F1) 24%, rgba(30, 41, 59, 0.8));
  border: 1px solid color-mix(in srgb, var(--plat-color, #6366F1) 48%, transparent);
  color: #F1F5F9;
}
.status-pill--vacant {
  background: rgba(16, 185, 129, 0.18);
  border: 1px solid rgba(52, 211, 153, 0.36);
  color: #34D399;
}
.status-pill--active {
  background: rgba(99, 102, 241, 0.2);
  border: 1px solid rgba(129, 140, 248, 0.36);
  color: #C7D2FE;
}
.status-pill--pw {
  background: rgba(245, 158, 11, 0.18);
  border: 1px solid rgba(251, 191, 36, 0.36);
  color: #FBBF24;
}

.preview-titles {
  min-width: 0;
}
.game-title {
  margin: 0;
  font-size: 18px;
  font-weight: 700;
  line-height: 1.3;
  color: #F8FAFC;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
}
.game-title-en {
  margin: 2px 0 0;
  font-size: 12px;
  color: #94A3B8;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.preview-meta {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  color: #CBD5E1;
  min-width: 0;
}
.host-tag {
  font-weight: 600;
  color: #E2E8F0;
}
.meta-sep { color: #64748B; }
.room-label {
  color: #94A3B8;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.room-code-box {
  margin-top: 2px;
  display: inline-flex;
  align-items: baseline;
  gap: 10px;
  padding: 6px 12px;
  border-radius: 8px;
  background: rgba(30, 41, 59, 0.85);
  border: 1px solid rgba(129, 140, 248, 0.3);
  align-self: flex-start;
}
.rc-label {
  font-size: 11px;
  color: #94A3B8;
}
.rc-value {
  font-size: 20px;
  font-weight: 700;
  letter-spacing: 0.08em;
  color: #F8FAFC;
}
.rom-hint-box {
  margin-top: 2px;
  font-size: 12px;
  color: #94A3B8;
}

.preview-qr-col {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 6px;
}
.qr-box {
  width: 104px;
  height: 104px;
  padding: 6px;
  border-radius: 10px;
  background: #FFFFFF;
  box-shadow: 0 4px 12px rgba(0, 0, 0, 0.25);
  flex-shrink: 0;
}
.qr-box :deep(svg) {
  width: 100%;
  height: 100%;
  display: block;
}
.qr-caption {
  font-size: 11px;
  color: #CBD5E1;
  text-align: center;
  line-height: 1.3;
}

.slogan-box {
  padding: 10px 12px;
  border-radius: var(--r-sm);
  background: var(--bg-2);
  border: 1px solid var(--border);
}
.slogan-text {
  font-size: 12.5px;
  line-height: 1.55;
  color: var(--text-secondary);
  word-break: break-all;
  user-select: text;
}

.feedback-banner {
  padding: 8px 12px;
  border-radius: var(--r-sm);
  background: color-mix(in srgb, var(--success) 14%, transparent);
  border: 1px solid color-mix(in srgb, var(--success) 32%, transparent);
  color: var(--success);
  font-size: 13px;
  font-weight: 600;
  text-align: center;
}

.actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.action-main {
  flex: 1 1 160px;
}
.action-sub {
  flex: 1 1 140px;
}
.action-link {
  flex: 0 0 auto;
}

@media (max-width: 560px) {
  .dialog {
    padding: 18px 16px;
  }
  .preview-body {
    grid-template-columns: 92px minmax(0, 1fr);
  }
  .preview-cover {
    width: 92px;
    height: 132px;
  }
  .preview-qr-col {
    grid-column: 1 / -1;
    flex-direction: row;
    justify-content: center;
    padding-top: 8px;
    border-top: 1px solid rgba(148, 163, 184, 0.16);
    gap: 12px;
  }
  .qr-box {
    width: 84px;
    height: 84px;
  }
  .qr-caption {
    text-align: left;
    font-size: 12px;
  }
}
</style>
