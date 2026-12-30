<template>
  <Transition name="slide">
    <aside
      v-if="open"
      ref="panelRef"
      class="room-panel"
      :class="{ 'is-compact': isCompactHeight, 'is-ultra-compact': isUltraCompactHeight }"
      :style="panelInlineStyle"
      role="region"
      aria-label="房间面板"
      tabindex="-1"
      @click.stop
      @keydown="onPanelKeydown"
    >
      <header class="rp-head">
        <div class="rp-title">
          <span class="rp-code" :title="`房间码 ${code}`">{{ code }}</span>
          <button
            type="button"
            class="rp-copy-btn"
            data-testid="copy-room-invite"
            @click="copyInvite"
          >
            {{ copiedInvite ? '已复制' : '复制邀请' }}
          </button>
          <button
            type="button"
            class="rp-copy-btn rp-share-btn"
            data-testid="open-room-share-card"
            @click="$emit('share-card')"
          >
            分享卡片
          </button>
          <button
            v-if="isUltraCompactHeight"
            type="button"
            class="rp-copy-btn rp-members-toggle"
            data-testid="room-members-toggle"
            :aria-expanded="membersExpandedInCompact"
            @click="membersExpandedInCompact = !membersExpandedInCompact"
          >
            成员({{ sortedPeers.length }})
          </button>
          <span class="rp-state" :class="statusBadge.tone" data-testid="room-panel-status">
            {{ statusBadge.label }}
          </span>
        </div>
        <button type="button" class="rp-close" @click="$emit('close')" aria-label="关闭房间面板">×</button>
      </header>

      <div v-if="copyFallbackUrl" class="rp-copy-fallback" data-testid="copy-fallback-box">
        <span class="rp-copy-fallback-label">自动复制受限，请手动复制：</span>
        <div class="rp-copy-fallback-row">
          <input
            ref="fallbackInputRef"
            type="text"
            readonly
            :value="copyFallbackUrl"
            aria-label="邀请链接"
            @focus="$event.target.select()"
            @keydown.stop
            @keyup.stop
            @keypress.stop
          />
          <button type="button" class="rp-copy-btn" @click="copyFallbackUrl = ''">收起</button>
        </div>
      </div>

      <section
        v-show="!isUltraCompactHeight || membersExpandedInCompact"
        class="rp-members"
      >
        <div v-if="!isCompactHeight" class="rp-section-head">
          <span class="rp-section-title">房间成员 ({{ sortedPeers.length }})</span>
          <span v-if="!allowPlay" class="rp-mode-tag">全员观战模式</span>
        </div>
        <ul class="rp-list">
          <li v-for="p in sortedPeers" :key="p.id" :class="{ me: p.id === mePeerId }">
            <div class="m-info">
              <span class="m-name">{{ p.username || '游客' }}</span>
              <span v-if="p.isHost" class="m-host">房主 1P</span>
              <span v-else-if="allowPlay && p.id === p2PeerId" class="m-p2">2P 玩家</span>
              <span v-else class="m-observer">观战</span>
              <span
                v-if="peerRtt(p.id) !== null"
                class="m-ping"
                :class="pingTier(peerRtt(p.id))"
                :title="`实时网络往返延迟 ${peerRtt(p.id)} ms`"
              >
                {{ peerRtt(p.id) }}ms
              </span>
            </div>

            <div v-if="connected && allowPlay" class="m-actions">
              <template v-if="isHost && !p.isHost">
                <button
                  v-if="p.id === p2PeerId"
                  type="button"
                  class="rp-seat-btn warn"
                  :data-testid="`revoke-p2-${p.id}`"
                  @click="$emit('assign-p2', null)"
                >
                  收回 2P
                </button>
                <button
                  v-else
                  type="button"
                  class="rp-seat-btn"
                  :data-testid="`assign-p2-${p.id}`"
                  @click="$emit('assign-p2', p.id)"
                >
                  设为 2P
                </button>
              </template>
              <template v-else-if="!isHost && p.id === mePeerId">
                <button
                  v-if="p.id === p2PeerId"
                  type="button"
                  class="rp-seat-btn warn"
                  data-testid="release-p2-btn"
                  @click="$emit('release-p2')"
                >
                  让出 2P
                </button>
                <button
                  v-else-if="!p2PeerId"
                  type="button"
                  class="rp-seat-btn"
                  data-testid="claim-p2-btn"
                  @click="$emit('claim-p2')"
                >
                  坐上 2P
                </button>
              </template>
            </div>
          </li>
        </ul>
      </section>

      <section class="rp-chat">
        <div v-if="!isCompactHeight" class="rp-section-title">聊天</div>
        <div class="rp-log" ref="logRef" aria-live="polite">
          <div v-for="(c, i) in chat" :key="i" class="msg" :class="{ me: c.from === mePeerId }">
            <span class="msg-from">{{ c.fromName || '匿名' }}</span>
            <span class="msg-text">{{ c.text }}</span>
          </div>
        </div>

        <div v-if="!isUltraCompactHeight" class="rp-quick-bar">
          <button
            v-for="phrase in QUICK_PHRASES"
            :key="phrase"
            type="button"
            class="rp-quick-btn"
            data-testid="quick-phrase-btn"
            :disabled="!connected || quickCoolingDown"
            @click="sendQuickPhrase(phrase)"
          >
            {{ phrase }}
          </button>
        </div>

        <form class="rp-input" @submit.prevent="submit">
          <input
            v-model="draft"
            data-testid="room-chat-input"
            placeholder="说点什么…"
            maxlength="500"
            :disabled="!connected"
            @keydown.stop="onInputKeydown"
            @keyup.stop
            @keypress.stop
          />
          <button type="submit" :disabled="!draft.trim() || !connected">发送</button>
        </form>
      </section>
    </aside>
  </Transition>
</template>

<script setup>
import { ref, computed, watch, nextTick, onMounted, onBeforeUnmount } from 'vue'
import { useToast } from '../../composables/useDialog.js'

const QUICK_PHRASES = Object.freeze([
  '🪙 投币开打！',
  '🔥 漂亮！',
  '⏳ 等我一下',
  '🎮 换人上！',
  '👏 好配合！',
])

const props = defineProps({
  open: Boolean,
  code: String,
  connected: Boolean,
  isHost: Boolean,
  allowPlay: { type: Boolean, default: true },
  hasHost: { type: Boolean, default: true },
  streamActive: { type: Boolean, default: false },
  roomClosed: { type: Boolean, default: false },
  mePeerId: String,
  p2PeerId: { type: String, default: null },
  latencies: { type: Object, default: () => ({}) },
  peers: { type: Object, default: () => ({}) },
  chat: { type: Array, default: () => [] },
})
const emit = defineEmits(['close', 'send', 'assign-p2', 'claim-p2', 'release-p2', 'share-card'])

const toast = useToast()
const panelRef = ref(null)
const fallbackInputRef = ref(null)
const draft = ref('')
const logRef = ref(null)
const quickCoolingDown = ref(false)
const copiedInvite = ref(false)
const copyFallbackUrl = ref('')
const membersExpandedInCompact = ref(false)
const viewportHeight = ref(typeof window !== 'undefined' ? window.innerHeight : 800)
const viewportWidth = ref(typeof window !== 'undefined' ? window.innerWidth : 1280)
const viewportOffsetTop = ref(0)
let cooldownTimer = null
let copiedTimer = null

const isCompactHeight = computed(() => viewportHeight.value <= 480)
const isUltraCompactHeight = computed(() => viewportHeight.value <= 300)

const panelInlineStyle = computed(() => {
  if (typeof window === 'undefined') return undefined
  const mobile = viewportWidth.value <= 600
  const short = viewportHeight.value <= 480
  if (!mobile && !short) return undefined
  const topPad = short ? 4 : 56
  const bottomPad = short ? 4 : 8
  const topPx = Math.max(0, Math.round(viewportOffsetTop.value + topPad))
  const heightPx = Math.max(120, Math.round(viewportHeight.value - topPad - bottomPad))
  return {
    top: `${topPx}px`,
    bottom: 'auto',
    height: `${heightPx}px`,
  }
})

const statusBadge = computed(() => {
  if (props.roomClosed) return { label: '已结束', tone: 'closed' }
  if (!props.connected) return { label: '重连中…', tone: 'pending' }
  if (props.isHost) return { label: '房主在线', tone: 'ok' }
  if (!props.hasHost) return { label: '等待房主', tone: 'pending' }
  if (props.streamActive) return { label: '已连线', tone: 'ok' }
  return { label: '画面连接中', tone: 'pending' }
})

function syncVisualViewport() {
  if (typeof window === 'undefined') return
  const vv = window.visualViewport
  if (vv) {
    viewportHeight.value = Math.round(vv.height || window.innerHeight)
    viewportWidth.value = Math.round(vv.width || window.innerWidth)
    viewportOffsetTop.value = Math.round(vv.offsetTop || 0)
  } else {
    viewportHeight.value = window.innerHeight
    viewportWidth.value = window.innerWidth
    viewportOffsetTop.value = 0
  }
}

watch(isUltraCompactHeight, (ultra) => {
  if (!ultra) membersExpandedInCompact.value = false
})

async function writeClipboardText(text) {
  try {
    if (typeof navigator !== 'undefined' && typeof navigator.clipboard?.writeText === 'function') {
      await navigator.clipboard.writeText(text)
      return true
    }
  } catch {}
  try {
    if (typeof document !== 'undefined' && typeof document.execCommand === 'function') {
      const ta = document.createElement('textarea')
      ta.value = text
      ta.setAttribute('readonly', '')
      ta.style.position = 'fixed'
      ta.style.top = '-9999px'
      ta.style.opacity = '0'
      document.body.appendChild(ta)
      ta.select()
      ta.setSelectionRange?.(0, text.length)
      const ok = Boolean(document.execCommand('copy'))
      document.body.removeChild(ta)
      return ok
    }
  } catch {}
  return false
}

async function copyInvite() {
  const cleanCode = String(props.code || '').trim()
  const origin =
    typeof window !== 'undefined' && window.location?.origin
      ? window.location.origin
      : ''
  const inviteUrl = cleanCode
    ? `${origin}/join/${encodeURIComponent(cleanCode)}`
    : (typeof window !== 'undefined' && window.location?.href ? window.location.href : '')
  const ok = await writeClipboardText(inviteUrl)
  if (!ok) {
    copiedInvite.value = false
    copyFallbackUrl.value = inviteUrl
    toast.error('复制失败，请手动复制房间码或链接')
    await nextTick()
    fallbackInputRef.value?.focus?.()
    fallbackInputRef.value?.select?.()
    return
  }
  copyFallbackUrl.value = ''
  copiedInvite.value = true
  toast.success('已复制邀请链接')
  if (copiedTimer) clearTimeout(copiedTimer)
  copiedTimer = setTimeout(() => {
    copiedInvite.value = false
    copiedTimer = null
  }, 1500)
}

const sortedPeers = computed(() => {
  const arr = Object.values(props.peers || {})
  arr.sort((a, b) => {
    if (a.isHost !== b.isHost) return (b.isHost ? 1 : 0) - (a.isHost ? 1 : 0)
    const aP2 = a.id === props.p2PeerId ? 1 : 0
    const bP2 = b.id === props.p2PeerId ? 1 : 0
    return bP2 - aP2
  })
  return arr
})

function peerRtt(peerId) {
  const val = props.latencies?.[peerId]
  return Number.isFinite(val) && val > 0 ? Math.round(val) : null
}

function pingTier(ms) {
  if (ms <= 60) return 'ping-good'
  if (ms <= 140) return 'ping-fair'
  return 'ping-poor'
}

function onInputKeydown(e) {
  if (e.key === 'Escape') {
    e.currentTarget?.blur?.()
  }
}

function onPanelKeydown(e) {
  if (e.key === 'Escape') {
    e.stopPropagation()
    emit('close')
  }
}

function sendQuickPhrase(phrase) {
  if (!props.connected || quickCoolingDown.value) return
  emit('send', phrase)
  quickCoolingDown.value = true
  if (cooldownTimer) clearTimeout(cooldownTimer)
  cooldownTimer = setTimeout(() => {
    quickCoolingDown.value = false
    cooldownTimer = null
  }, 1200)
}

function submit() {
  const text = draft.value.trim()
  if (!text) return
  emit('send', text)
  draft.value = ''
}

watch(() => props.chat.length, async () => {
  await nextTick()
  if (logRef.value) logRef.value.scrollTop = logRef.value.scrollHeight
})

onMounted(() => {
  syncVisualViewport()
  if (typeof window !== 'undefined') {
    window.addEventListener('resize', syncVisualViewport)
    window.visualViewport?.addEventListener?.('resize', syncVisualViewport)
    window.visualViewport?.addEventListener?.('scroll', syncVisualViewport)
  }
})

onBeforeUnmount(() => {
  if (cooldownTimer) clearTimeout(cooldownTimer)
  if (copiedTimer) clearTimeout(copiedTimer)
  if (typeof window !== 'undefined') {
    window.removeEventListener('resize', syncVisualViewport)
    window.visualViewport?.removeEventListener?.('resize', syncVisualViewport)
    window.visualViewport?.removeEventListener?.('scroll', syncVisualViewport)
  }
})
</script>

<style scoped>
.room-panel {
  position: fixed;
  right: 16px;
  top: 64px;
  bottom: 16px;
  width: 332px;
  max-width: calc(100vw - 32px);
  background: rgba(20, 20, 22, 0.94);
  backdrop-filter: blur(24px);
  -webkit-backdrop-filter: blur(24px);
  border: 1px solid rgba(255, 255, 255, 0.12);
  border-radius: 18px;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  color: #f4f4f5;
  z-index: 50;
  box-shadow: 0 20px 60px rgba(0, 0, 0, 0.5);
}
.rp-head {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 12px 14px 10px;
  border-bottom: 1px solid rgba(255, 255, 255, 0.08);
}
.rp-title { display: flex; align-items: center; flex-wrap: wrap; gap: 6px; min-width: 0; }
.rp-code  { font-family: ui-monospace, monospace; font-size: 14px; font-weight: 700; letter-spacing: 0.12em; color: #fff; }
.rp-copy-btn {
  min-height: 36px;
  padding: 4px 10px;
  border-radius: 8px;
  border: 1px solid rgba(255, 255, 255, 0.2);
  background: rgba(255, 255, 255, 0.1);
  color: #f4f4f5;
  font-size: 12px;
  font-family: inherit;
  white-space: nowrap;
  flex-shrink: 0;
  cursor: pointer;
}
.rp-copy-btn:hover { background: rgba(255, 255, 255, 0.18); color: #fff; }
.rp-share-btn {
  border-color: rgba(74, 222, 128, 0.5);
  background: rgba(22, 101, 52, 0.55);
  color: #dcfce7;
}
.rp-share-btn:hover {
  background: rgba(22, 101, 52, 0.78);
  color: #fff;
}
.rp-state {
  font-size: 11px;
  font-weight: 600;
  padding: 2px 8px;
  border-radius: 999px;
  color: #fff;
  background: rgba(255, 255, 255, 0.12);
  white-space: nowrap;
}
.rp-state.ok { background: rgba(22, 101, 52, 0.75); color: #dcfce7; }
.rp-state.pending { background: rgba(146, 64, 14, 0.8); color: #fef3c7; }
.rp-state.closed { background: rgba(153, 27, 27, 0.8); color: #fee2e2; }
.rp-close {
  flex-shrink: 0;
  min-width: 44px; min-height: 44px;
  border-radius: 50%;
  background: transparent; color: rgba(255,255,255,0.82);
  border: 0; cursor: pointer; font-size: 20px; line-height: 1;
  display: inline-flex; align-items: center; justify-content: center;
}
.rp-close:hover { background: rgba(255,255,255,0.12); color: #fff; }

.rp-copy-fallback {
  flex-shrink: 0;
  padding: 8px 14px;
  background: rgba(146, 64, 14, 0.35);
  border-bottom: 1px solid rgba(251, 191, 36, 0.3);
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.rp-copy-fallback-label { font-size: 12px; color: #fef3c7; }
.rp-copy-fallback-row { display: flex; gap: 6px; align-items: center; }
.rp-copy-fallback-row input {
  flex: 1;
  min-width: 0;
  padding: 6px 8px;
  border-radius: 6px;
  border: 1px solid rgba(255, 255, 255, 0.25);
  background: rgba(0, 0, 0, 0.45);
  color: #fff;
  font-size: 12px;
  font-family: ui-monospace, monospace;
}

.rp-section-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: 6px;
}
.rp-section-title {
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.08em;
  color: rgba(255,255,255,0.72);
  margin-bottom: 6px;
}
.rp-section-head .rp-section-title { margin-bottom: 0; }
.rp-mode-tag {
  font-size: 11px;
  padding: 2px 6px;
  border-radius: 4px;
  background: rgba(255, 255, 255, 0.12);
  color: rgba(255, 255, 255, 0.88);
}

.rp-members {
  flex-shrink: 0;
  padding: 10px 14px;
  border-bottom: 1px solid rgba(255, 255, 255, 0.08);
}
.rp-list { list-style: none; padding: 0; margin: 0; display: flex; flex-direction: column; gap: 5px; max-height: 168px; overflow-y: auto; }
.rp-list li {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  padding: 5px 8px;
  border-radius: 8px;
  font-size: 13px;
}
.rp-list li.me { background: color-mix(in srgb, var(--accent) 22%, transparent); }
.m-info {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  flex: 1;
}
.m-name {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: #fff;
}
.m-host {
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 4px;
  background: rgba(146, 64, 14, 0.65);
  color: #fef3c7;
  font-weight: 600;
  white-space: nowrap;
}
.m-p2 {
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 4px;
  background: rgba(22, 101, 52, 0.72);
  color: #dcfce7;
  font-weight: 600;
  white-space: nowrap;
}
.m-observer {
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 4px;
  background: rgba(255,255,255,0.14);
  color: rgba(255,255,255,0.88);
  white-space: nowrap;
}
.m-ping {
  font-family: ui-monospace, monospace;
  font-size: 11px;
  padding: 1px 5px;
  border-radius: 4px;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.ping-good { background: rgba(22, 101, 52, 0.65); color: #dcfce7; }
.ping-fair { background: rgba(146, 64, 14, 0.7); color: #fef3c7; }
.ping-poor { background: rgba(153, 27, 27, 0.75); color: #fee2e2; }

.m-actions { flex-shrink: 0; }
.rp-seat-btn {
  min-height: 36px;
  padding: 4px 10px;
  border-radius: 8px;
  border: 1px solid rgba(129, 140, 248, 0.65);
  background: rgba(67, 56, 202, 0.6);
  color: #eef2ff;
  font-size: 12px;
  font-weight: 600;
  font-family: inherit;
  white-space: nowrap;
  cursor: pointer;
}
.rp-seat-btn:hover { background: rgba(67, 56, 202, 0.85); color: #fff; }
.rp-seat-btn.warn {
  border-color: rgba(251, 191, 36, 0.6);
  background: rgba(146, 64, 14, 0.65);
  color: #fef3c7;
}
.rp-seat-btn.warn:hover { background: rgba(146, 64, 14, 0.88); }

.rp-chat {
  flex: 1 1 0;
  display: flex;
  flex-direction: column;
  min-height: 0;
  padding: 10px 14px 12px;
  overflow: hidden;
}
.rp-log {
  flex: 1 1 0;
  min-height: 44px;
  overflow-y: auto;
  overflow-x: hidden;
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding-right: 4px;
  margin-bottom: 8px;
}
.msg {
  font-size: 13px;
  line-height: 1.45;
  min-width: 0;
}
.msg-from {
  color: rgba(255,255,255,0.74);
  margin-right: 6px;
  font-weight: 600;
  white-space: nowrap;
  word-break: keep-all;
}
.msg.me .msg-from { color: #93c5fd; }
.msg-text {
  color: #f4f4f5;
  overflow-wrap: anywhere;
  word-break: break-word;
}

.rp-quick-bar {
  flex-shrink: 0;
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  padding-bottom: 8px;
}
.rp-quick-btn {
  flex-shrink: 0;
  min-height: 32px;
  padding: 4px 9px;
  border-radius: 999px;
  border: 1px solid rgba(255, 255, 255, 0.18);
  background: rgba(255, 255, 255, 0.08);
  color: #f4f4f5;
  font-size: 11px;
  font-family: inherit;
  white-space: nowrap;
  cursor: pointer;
}
.rp-quick-btn:hover:not(:disabled) {
  background: rgba(255, 255, 255, 0.16);
  color: #fff;
}
.rp-quick-btn:disabled { opacity: 0.45; cursor: not-allowed; }

.rp-input {
  flex-shrink: 0;
  display: flex;
  gap: 8px;
  align-items: stretch;
}
.rp-input input {
  flex: 1;
  min-width: 0;
  min-height: 44px;
  background: rgba(255,255,255,0.08);
  border: 1px solid rgba(255,255,255,0.16);
  border-radius: 10px;
  padding: 8px 12px;
  color: #fff;
  font-size: 13px;
  outline: none;
}
.rp-input input::placeholder { color: rgba(255,255,255,0.6); }
.rp-input input:focus { border-color: #60a5fa; }
.rp-input button {
  flex-shrink: 0;
  white-space: nowrap;
  min-height: 44px;
  background: #4F46E5;
  color: #fff;
  border: 0;
  border-radius: 10px;
  padding: 0 14px;
  font-size: 13px;
  font-weight: 600;
  font-family: inherit;
  cursor: pointer;
}
.rp-input button:hover:not(:disabled) { background: #4338CA; }
.rp-input button:disabled { opacity: 0.45; cursor: not-allowed; }

.slide-enter-active, .slide-leave-active { transition: transform 0.22s ease, opacity 0.22s ease; }
.slide-enter-from, .slide-leave-to { transform: translateX(12px); opacity: 0; }

/* Compact height mode (landscape mobile / soft keyboard open) */
.room-panel.is-compact .rp-head { padding: 6px 10px; }
.room-panel.is-compact .rp-close { min-width: 36px; min-height: 36px; font-size: 18px; }
.room-panel.is-compact .rp-copy-btn { min-height: 30px; padding: 2px 8px; font-size: 11px; }
.room-panel.is-compact .rp-members { padding: 6px 10px; }
.room-panel.is-compact .rp-list {
  flex-direction: row;
  flex-wrap: nowrap;
  overflow-x: auto;
  overflow-y: hidden;
  max-height: 42px;
  gap: 6px;
}
.room-panel.is-compact .rp-list li { flex-shrink: 0; padding: 3px 8px; font-size: 12px; }
.room-panel.is-compact .rp-seat-btn { min-height: 28px; padding: 2px 8px; font-size: 11px; }
.room-panel.is-compact .rp-chat { padding: 6px 10px 8px; }
.room-panel.is-compact .rp-log { margin-bottom: 4px; gap: 4px; }
.room-panel.is-compact .rp-quick-bar {
  flex-wrap: nowrap;
  overflow-x: auto;
  padding-bottom: 5px;
  scrollbar-width: none;
  -webkit-mask-image: linear-gradient(90deg, #000 88%, transparent 100%);
  mask-image: linear-gradient(90deg, #000 88%, transparent 100%);
}
.room-panel.is-compact .rp-quick-bar::-webkit-scrollbar { display: none; }
.room-panel.is-compact .rp-quick-btn { min-height: 28px; padding: 2px 8px; }
.room-panel.is-compact .rp-input input { min-height: 34px; padding: 4px 10px; }
.room-panel.is-compact .rp-input button { min-height: 34px; padding: 0 12px; }

.room-panel.is-ultra-compact .rp-head { padding: 4px 8px; }
.room-panel.is-ultra-compact .rp-chat { padding: 4px 8px 6px; }
.room-panel.is-ultra-compact .rp-log { min-height: 52px; }
.room-panel.is-ultra-compact .rp-input input { min-height: 32px; padding: 3px 10px; }
.room-panel.is-ultra-compact .rp-input button { min-height: 32px; padding: 0 12px; }

@media (max-width: 768px), (pointer: coarse) {
  .rp-input input { font-size: 16px; }
  .rp-copy-btn { min-height: 44px; padding: 6px 10px; }
  .rp-seat-btn { min-height: 44px; padding: 6px 12px; }
  .room-panel.is-compact .rp-copy-btn { min-height: 30px; padding: 2px 8px; }
  .room-panel.is-compact .rp-seat-btn { min-height: 28px; padding: 2px 8px; }
  .room-panel.is-compact .rp-input input { font-size: 16px; }
}

@media (max-width: 600px) {
  .room-panel {
    right: 8px;
    left: 8px;
    width: auto;
    max-width: none;
    top: 56px;
    bottom: 8px;
  }
}
</style>
