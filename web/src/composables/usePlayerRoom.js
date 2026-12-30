import { computed, nextTick, reactive, ref, shallowRef, watch } from 'vue'
import { api } from '../api/client.js'
import { useRoomSignal } from './useRoomSignal.js'
import { useWebRTC } from './useWebRTC.js'
import { useDialog, useToast } from './useDialog.js'
import { normalizeKeyboardKey } from './useInputMapping.js'
import { isEditableEventTarget } from '../utils/editableTarget.js'
import { safeGetItem, safeGetJson, safeRemoveItem, safeSetItem } from '../utils/safeStorage.js'

const ROOM_JOIN_CACHE_TTL_MS = 60_000
const MAX_PENDING_GUESTS = 256
const MAX_GUEST_RECONNECT_ATTEMPTS = 5
const GUEST_RECONNECT_BASE_MS = 250
const SLOW_GUEST_RECONNECT_MS = 15_000
const MAX_TICKET_REFRESH_ATTEMPTS = 3
const INPUT_STATE_HEARTBEAT_MS = 300

let pendingSoloShareHandoff = null

function normalizeRoomCode(code) {
  return String(code || '').trim().toUpperCase()
}

export function roomTicketStorageKey(code) {
  return `room:${normalizeRoomCode(code)}:ticket`
}

export function roomJoinCacheStorageKey(code) {
  return `room:${normalizeRoomCode(code)}:join-cache`
}

export function roomPasswordStorageKey(code) {
  return `room:${normalizeRoomCode(code)}:pw`
}

export function readRoomTicket(code) {
  const normalized = normalizeRoomCode(code)
  if (!normalized) return ''
  const raw = safeGetItem('session', roomTicketStorageKey(normalized), '')
  if (!raw) return ''
  if (raw.trim().startsWith('{')) {
    try {
      const parsed = JSON.parse(raw)
      return typeof parsed?.ticket === 'string' ? parsed.ticket.trim() : ''
    } catch {
      return ''
    }
  }
  return raw.trim()
}

export function writeRoomTicket(code, ticket) {
  const normalized = normalizeRoomCode(code)
  const clean = typeof ticket === 'string' ? ticket.trim() : ''
  if (!normalized || !clean) return false
  return safeSetItem('session', roomTicketStorageKey(normalized), clean)
}

export function clearRoomTicket(code) {
  const normalized = normalizeRoomCode(code)
  if (!normalized) return false
  return safeRemoveItem('session', roomTicketStorageKey(normalized))
}

export function readRoomJoinCache(code) {
  const normalized = normalizeRoomCode(code)
  if (!normalized) return null
  const cached = safeGetJson('session', roomJoinCacheStorageKey(normalized), null)
  if (!cached || typeof cached !== 'object') return null
  const savedAt = Number(cached.savedAt || 0)
  if (!savedAt || Date.now() - savedAt > ROOM_JOIN_CACHE_TTL_MS) {
    safeRemoveItem('session', roomJoinCacheStorageKey(normalized))
    return null
  }
  return cached
}

export function clearRoomJoinCache(code) {
  const normalized = normalizeRoomCode(code)
  if (!normalized) return false
  return safeRemoveItem('session', roomJoinCacheStorageKey(normalized))
}

export function readRoomPassword(code) {
  const normalized = normalizeRoomCode(code)
  if (!normalized) return ''
  return safeGetItem('session', roomPasswordStorageKey(normalized), '') || ''
}

export function writeRoomPassword(code, pw) {
  const normalized = normalizeRoomCode(code)
  if (!normalized) return false
  return safeSetItem('session', roomPasswordStorageKey(normalized), pw)
}

export function clearRoomPassword(code) {
  const normalized = normalizeRoomCode(code)
  if (!normalized) return false
  return safeRemoveItem('session', roomPasswordStorageKey(normalized))
}

export function formatRoomApiError(err, fallback = '加入房间失败，请稍后重试') {
  const code = err?.code
  switch (code) {
    case 'guest_play_disabled':
      return '管理员已关闭游客联机，请先登录'
    case 'netplay_disabled':
      return '管理员已关闭联机功能'
    case 'room_not_found':
      return '房间不存在或已关闭'
    case 'room_closed':
      return '这个房间已经结束啦'
    case 'rate_limited':
      return '尝试过于频繁，请稍后再试'
    case 'timeout':
      return '请求超时，请检查网络后重试'
    case 'network_error':
      return '网络连接失败，请检查网络后重试'
    case 'room_password_required':
      return '此房间需要密码'
    case 'bad_room_password':
      return '房间密码不正确，请重试'
    case 'too_many_rooms':
      return '你创建的房间已达上限，请先关闭旧房间'
    case 'too_many_connections':
      return '当前连接数已达上限，请稍后再试'
    case 'private_rom_public_room':
      return '私密游戏不能创建公开房间'
    default:
      return err?.message || fallback
  }
}

export function mapSignalErrorReason(reason) {
  switch (reason) {
    case 'netplay-disabled':
      return '管理员已关闭联机功能'
    case 'guest-play-disabled':
      return '管理员已关闭游客联机，请先登录'
    case 'room-not-found':
      return '房间不存在或已关闭'
    case 'room-closed':
      return '这个房间已经结束啦'
    case 'host-offline':
      return '房主不在线，请稍后再试'
    case 'room-full':
      return '房间已满（最多 8 人），请稍后再试'
    case 'ticket-required':
    case 'ticket-expired':
    case 'invalid-ticket':
    case 'ticket-identity-mismatch':
      return '联机凭证已失效，正在重新获取…'
    case 'password-changed':
      return '房间密码已变更，请重新输入'
    default:
      return reason ? `信令错误：${reason}` : '联机连接异常'
  }
}

export function pingQualityClass(ms) {
  if (ms <= 60) return 'ping-good'
  if (ms <= 140) return 'ping-fair'
  return 'ping-poor'
}

function cloneAudioTracks(audioStream) {
  if (!audioStream || typeof audioStream.getAudioTracks !== 'function') return []
  const tracks = audioStream.getAudioTracks() || []
  return tracks
    .filter((track) => track && track.readyState !== 'ended')
    .map((track) => (typeof track.clone === 'function' ? track.clone() : track))
}

function isLiveTrack(track) {
  return Boolean(track && track.readyState !== 'ended')
}

export function usePlayerRoom({
  route,
  router,
  playerInstanceId,
  authUser,
  isAuthed,
  romMeta,
  rom,
  biosReady,
  initialSram,
  booted,
  isArcade,
  portalRef,
  remoteVideoRef,
  audioVolume,
  mapping,
  player2KeyMap,
  retroarchConfig,
  blockingOverlayOpen,
  fatalError,
  showRoom,
  displayName,
  netplayEnabled,
  dispatchMappedKey,
  startMappedPulse,
  releaseMappedPulses,
  clearGuestControlLocks,
  flushProgressBeforeExit,
  openShareCard,
  showLocalToast,
  isUnmounted,
}) {
  const dialog = useDialog()
  const toast = useToast()
  const activeRoomCode = ref(normalizeRoomCode(route?.query?.room) || null)
  const roomCode = computed(() => activeRoomCode.value)
  const isRoomMode = computed(() => Boolean(roomCode.value))
  const creatingSoloRoom = ref(false)
  const roomClosed = ref(false)
  const unreadChatCount = ref(0)

  let inPlaceSoloHostPromotion = false
  let guestKeysBound = false
  let focusInBound = false
  let signal = null
  let rtc = null
  let stopSignalWatch = null
  let roomClosedTimer = null
  let inputHeartbeatTimer = null
  let ticketRefreshAttempts = 0
  let refreshingTicket = false
  let hostCaptureStream = null
  let hostCaptureCanvas = null
  let hostCaptureHadAudio = false
  let drainingGuestInvites = false

  const signalConnected = ref(false)
  const signalMe = ref(null)
  const signalPeers = reactive({})
  const peerLatencies = reactive({})
  const signalChat = ref([])
  const roomInfo = ref(null)
  const p2PeerId = ref(null)
  const p2SeatManaged = ref(false)
  const liveRoomAllowPlay = ref(null)
  const hasTurnRelay = ref(false)
  const pendingRemoteStream = shallowRef(null)
  const remoteStreamActive = ref(false)
  const remoteStreamPlaying = ref(false)
  const isMuted = ref(true)
  const controlsChannelOpen = ref(false)
  const connectionStatus = ref('建立连接…')
  const roomPasswordRequired = ref(false)
  const roomPasswordDraft = ref('')
  const roomPasswordError = ref('')
  const roomPasswordBusy = ref(false)

  const heldNetplayP2Buttons = new Set()
  const heldGuestButtons = new Set()
  const peerLastInputSeq = new Map()
  const pendingGuestIds = new Set()
  const guestReconnectAttempts = new Map()
  const guestReconnectTimers = new Map()

  const hasHostInRoom = computed(() => Object.values(signalPeers).some((p) => p?.isHost))
  const isHostMode = computed(() => isRoomMode.value && !!signalMe.value?.isHost)
  const isGuestMode = computed(() => isRoomMode.value && signalMe.value && !signalMe.value.isHost)
  const roomAllowPlay = computed(() => {
    if (liveRoomAllowPlay.value !== null) return Boolean(liveRoomAllowPlay.value)
    return roomInfo.value?.allowPlay !== false
  })
  const canGuestPlay = computed(() => {
    if (!roomAllowPlay.value) return false
    if (isGuestMode.value && p2SeatManaged.value) {
      return Boolean(p2PeerId.value && p2PeerId.value === signalMe.value?.peerId)
    }
    return true
  })
  const primaryRoomPingMs = computed(() => {
    if (!isRoomMode.value) return null
    if (isHostMode.value) {
      if (p2PeerId.value && Number.isFinite(peerLatencies[p2PeerId.value])) {
        return Math.round(peerLatencies[p2PeerId.value])
      }
      const vals = Object.values(peerLatencies).filter(Number.isFinite)
      return vals.length ? Math.round(Math.min(...vals)) : null
    }
    const hostPeer = Object.values(signalPeers).find((p) => p?.isHost)
    if (hostPeer && Number.isFinite(peerLatencies[hostPeer.id])) {
      return Math.round(peerLatencies[hostPeer.id])
    }
    const vals = Object.values(peerLatencies).filter(Number.isFinite)
    return vals.length ? Math.round(vals[0]) : null
  })

  const REVERSE_KEY_MAP = computed(() => {
    const cfg = mapping.value.keyboard || {}
    const m = {}
    for (const [btn, key] of Object.entries(cfg)) m[key] = btn
    return m
  })

  function countGuestPeers() {
    let count = 0
    for (const p of Object.values(signalPeers)) {
      if (p && !p.isHost && p.id !== signalMe.value?.peerId) count += 1
    }
    return count
  }

  function syncViewerCountToRtc() {
    if (isHostMode.value) {
      rtc?.updateViewerCount?.(Math.max(1, countGuestPeers()))
    }
  }

  function isAuthorizedP2Sender(fromPeerId) {
    if (!roomAllowPlay.value) return false
    if (!p2SeatManaged.value) return true
    return Boolean(p2PeerId.value && fromPeerId === p2PeerId.value)
  }

  function syncRoomSeatFromMessage(msg) {
    if (!msg || typeof msg !== 'object') return
    if ('allowPlay' in msg && typeof msg.allowPlay === 'boolean') {
      liveRoomAllowPlay.value = msg.allowPlay
    }
    if ('p2PeerId' in msg) {
      const prev = p2PeerId.value
      p2SeatManaged.value = true
      p2PeerId.value = msg.p2PeerId || null
      if (prev !== p2PeerId.value) {
        peerLastInputSeq.clear()
        if (isHostMode.value) {
          releaseHeldNetplayP2Buttons()
        }
      }
    }
  }

  function notify(msg, type = 'info') {
    if (type === 'error') toast.error(msg)
    else if (type === 'success') toast.success(msg)
    else toast.info(msg)
  }

  function clearUnreadChat() {
    unreadChatCount.value = 0
  }

  watch(showRoom, (open) => {
    if (open) unreadChatCount.value = 0
  })

  function stopInputHeartbeat() {
    if (inputHeartbeatTimer) {
      clearInterval(inputHeartbeatTimer)
      inputHeartbeatTimer = null
    }
  }

  function sendGuestInputSnapshot({ reliable = true, unreliable = true } = {}) {
    if (!rtc || !signalMe.value || signalMe.value.isHost) return
    const buttons = [...heldGuestButtons]
    if (typeof rtc.sendInputState === 'function') {
      rtc.sendInputState(buttons, { reliable, unreliable })
    }
  }

  function ensureInputHeartbeat() {
    if (heldGuestButtons.size === 0) {
      stopInputHeartbeat()
      return
    }
    if (inputHeartbeatTimer) return
    inputHeartbeatTimer = setInterval(() => {
      if (heldGuestButtons.size === 0 || !isGuestMode.value || !canGuestPlay.value) {
        stopInputHeartbeat()
        return
      }
      sendGuestInputSnapshot({ reliable: true, unreliable: false })
    }, INPUT_STATE_HEARTBEAT_MS)
  }

  function releaseAllGuestHeldButtons({ forceSend = true } = {}) {
    const hadButtons = heldGuestButtons.size > 0
    if (!hadButtons) {
      stopInputHeartbeat()
      return
    }
    const released = [...heldGuestButtons]
    heldGuestButtons.clear()
    stopInputHeartbeat()
    if (!forceSend || !rtc || !signalMe.value || signalMe.value.isHost) return
    if (typeof rtc.sendInputState === 'function') {
      rtc.sendInputState([], { reliable: true, unreliable: true })
    } else {
      for (const button of released) {
        rtc.sendData?.({ type: 'input', action: 'up', button })
      }
    }
  }

  function promptRoomPassword(errMsg = '') {
    roomPasswordRequired.value = true
    roomPasswordError.value = errMsg
    fatalError.value = null
    roomClosed.value = false
    clearRoomTicket(roomCode.value)
    clearRoomJoinCache(roomCode.value)
    releaseAllGuestHeldButtons({ forceSend: false })
    teardownActiveSignalAndRtc()
  }

  function clearRoomClosedTimer() {
    if (roomClosedTimer) {
      clearTimeout(roomClosedTimer)
      roomClosedTimer = null
    }
  }

  function teardownActiveSignalAndRtc({ sendLeave = false } = {}) {
    if (stopSignalWatch) {
      try { stopSignalWatch() } catch {}
      stopSignalWatch = null
    }
    const prevRtc = rtc
    const prevSignal = signal
    rtc = null
    signal = null
    signalConnected.value = false
    controlsChannelOpen.value = false
    pendingGuestIds.clear()
    clearAllGuestReconnects()
    peerLastInputSeq.clear()
    stopInputHeartbeat()
    try { prevRtc?.close() } catch {}
    try {
      if (sendLeave && typeof prevSignal?.close === 'function') {
        prevSignal.close({ sendLeave: true })
      } else {
        prevSignal?.close?.()
      }
    } catch {}
  }

  function clearRemoteStream() {
    pendingRemoteStream.value = null
    remoteStreamPlaying.value = false
    remoteStreamActive.value = false
    const video = remoteVideoRef.value
    if (!video) return
    try { video.pause?.() } catch {}
    try { video.srcObject = null } catch {}
  }

  function attachRemoteStream(stream) {
    pendingRemoteStream.value = stream || null
    const v = remoteVideoRef.value
    if (!v || !stream) return
    if (v.srcObject !== stream) {
      v.srcObject = stream
      v.volume = audioVolume.value / 100
      v.muted = true
      isMuted.value = true
    }
    if (v.paused !== false) {
      v.play?.().catch?.((err) => {
        if (err?.name === 'AbortError') return
        console.warn('[webrtc] video.play() blocked:', err)
        remoteStreamActive.value = false
      })
    }
  }

  watch(remoteVideoRef, (video) => {
    if (video && pendingRemoteStream.value) {
      attachRemoteStream(pendingRemoteStream.value)
    }
  })

  watch(romMeta, (meta) => {
    remoteStreamActive.value = !!meta && remoteStreamPlaying.value
  })

  function onVideoPlaying() {
    remoteStreamPlaying.value = true
    remoteStreamActive.value = !!romMeta.value
  }

  async function unmuteRemote() {
    const v = remoteVideoRef.value
    if (!v) return
    try {
      v.muted = false
      await v.play()
      isMuted.value = false
    } catch (err) {
      console.warn('[webrtc] unmute failed:', err)
    }
  }

  function setRemoteVideoMuted(muted) {
    const v = remoteVideoRef.value
    if (!v) return
    v.muted = muted
    isMuted.value = muted
  }

  function disposeHostCaptureStream() {
    try { hostCaptureStream?.getTracks?.().forEach((track) => track.stop?.()) } catch {}
    hostCaptureStream = null
    hostCaptureCanvas = null
    hostCaptureHadAudio = false
  }

  function clearGuestReconnect(peerId) {
    const timer = guestReconnectTimers.get(peerId)
    if (timer) clearTimeout(timer)
    guestReconnectTimers.delete(peerId)
    guestReconnectAttempts.delete(peerId)
  }

  function clearAllGuestReconnects() {
    for (const timer of guestReconnectTimers.values()) clearTimeout(timer)
    guestReconnectTimers.clear()
    guestReconnectAttempts.clear()
  }

  function scheduleGuestReconnect(peerId) {
    if (
      !peerId
      || !isHostMode.value
      || !signalPeers[peerId]
      || guestReconnectTimers.has(peerId)
      || roomClosed.value
    ) return

    const attempt = (guestReconnectAttempts.get(peerId) || 0) + 1
    guestReconnectAttempts.set(peerId, attempt)
    let delay
    if (attempt > MAX_GUEST_RECONNECT_ATTEMPTS) {
      connectionStatus.value = hasTurnRelay.value
        ? '连接不稳定，仍在低频重试中…（也可让对方刷新重进）'
        : '直连受阻，正在低频重试（跨网联机需配置 TURN 中继）'
      delay = SLOW_GUEST_RECONNECT_MS
    } else {
      delay = Math.min(4_000, GUEST_RECONNECT_BASE_MS * (2 ** (attempt - 1)))
    }
    const timer = setTimeout(() => {
      guestReconnectTimers.delete(peerId)
      if (!isHostMode.value || !signalPeers[peerId] || roomClosed.value) return
      queueGuestInvite(peerId)
    }, delay)
    guestReconnectTimers.set(peerId, timer)
  }

  function queueGuestInvite(peerId) {
    if (!peerId || pendingGuestIds.has(peerId) || roomClosed.value) return
    if (pendingGuestIds.size >= MAX_PENDING_GUESTS) return
    pendingGuestIds.add(peerId)
    drainPendingGuestInvites()
  }

  async function drainPendingGuestInvites() {
    if (drainingGuestInvites || !booted.value || !isHostMode.value || roomClosed.value) return
    drainingGuestInvites = true
    try {
      for (const peerId of [...pendingGuestIds]) {
        const started = await hostInviteGuest(peerId)
        pendingGuestIds.delete(peerId)
        if (!started) scheduleGuestReconnect(peerId)
      }
    } finally {
      drainingGuestInvites = false
      if (pendingGuestIds.size > 0 && booted.value && isHostMode.value && !roomClosed.value) {
        queueMicrotask(drainPendingGuestInvites)
      }
    }
  }

  async function hostInviteGuest(peerId) {
    await nextTick()
    if (!booted.value || !isHostMode.value || !rtc || roomClosed.value) return false
    const portal = portalRef.value
    const canvas = portal?.canvas
    if (!canvas?.captureStream) return false

    let stream
    try {
      const tracks = hostCaptureStream?.getTracks?.() || []
      const videoLive = hostCaptureStream
        && hostCaptureCanvas === canvas
        && tracks.some((track) => track?.kind === 'video' && isLiveTrack(track))
      if (!videoLive) {
        try { hostCaptureStream?.getTracks?.().forEach((track) => track.stop?.()) } catch {}
        hostCaptureStream = canvas.captureStream(60)
        hostCaptureCanvas = canvas
        hostCaptureHadAudio = false
        try {
          const audioStream = portal.captureAudioStream?.()
          const cloned = cloneAudioTracks(audioStream)
          for (const track of cloned) {
            hostCaptureStream.addTrack(track)
          }
          hostCaptureHadAudio = cloned.length > 0
        } catch (err) {
          console.warn('[host] audio capture failed, proceeding video-only', err)
        }
      } else if (hostCaptureHadAudio) {
        // Re-clone only when a previously captured audio track died.
        const hasLiveAudio = tracks.some((track) => track?.kind === 'audio' && isLiveTrack(track))
        if (!hasLiveAudio) {
          try {
            const audioStream = portal.captureAudioStream?.()
            const cloned = cloneAudioTracks(audioStream)
            for (const track of cloned) {
              hostCaptureStream.addTrack(track)
            }
            hostCaptureHadAudio = cloned.length > 0
          } catch (err) {
            console.warn('[host] audio re-capture failed, keeping video-only', err)
          }
        }
      }
      stream = hostCaptureStream
      if (!stream) return false
    } catch (err) {
      console.warn('[host] canvas capture failed, retaining invite', err)
      return false
    }

    try {
      syncViewerCountToRtc()
      const started = await rtc.startCall(peerId, stream)
      return started !== false
    } catch (err) {
      console.warn('[host] WebRTC offer failed, retaining invite', err)
      return false
    }
  }

  function dispatchP2Button(action, button) {
    if (action !== 'down' && action !== 'up') return
    const p2Map = player2KeyMap.value
    if (!p2Map || typeof button !== 'string' || !Object.hasOwn(p2Map, button)) return
    if (action === 'down') {
      if (heldNetplayP2Buttons.has(button)) return
      heldNetplayP2Buttons.add(button)
    } else {
      if (!heldNetplayP2Buttons.has(button)) return
      heldNetplayP2Buttons.delete(button)
    }
    dispatchMappedKey(action, p2Map[button])
  }

  function applyP2InputState(fromPeerId, seq, buttons) {
    if (!Number.isInteger(seq) || !Array.isArray(buttons)) return
    const prevSeq = peerLastInputSeq.get(fromPeerId) ?? 0
    if (seq <= prevSeq) return
    peerLastInputSeq.set(fromPeerId, seq)

    const p2Map = player2KeyMap.value
    const wanted = new Set()
    if (p2Map) {
      for (const b of buttons) {
        if (typeof b === 'string' && Object.hasOwn(p2Map, b)) wanted.add(b)
      }
    }
    for (const btn of [...heldNetplayP2Buttons]) {
      if (!wanted.has(btn)) dispatchP2Button('up', btn)
    }
    for (const btn of wanted) {
      if (!heldNetplayP2Buttons.has(btn)) dispatchP2Button('down', btn)
    }
  }

  function releaseHeldNetplayP2Buttons() {
    for (const btn of [...heldNetplayP2Buttons]) {
      heldNetplayP2Buttons.delete(btn)
      dispatchMappedKey('up', player2KeyMap.value[btn])
    }
    releaseMappedPulses('p2')
  }

  function guestKeyHandler(e) {
    if (!rtc || !signalMe.value || signalMe.value.isHost) return
    if (isEditableEventTarget(e.target) || blockingOverlayOpen.value) {
      if (e.type === 'keydown') releaseAllGuestHeldButtons()
      return
    }
    if (!canGuestPlay.value) {
      releaseAllGuestHeldButtons()
      return
    }
    const k = normalizeKeyboardKey(e.key, e.code, e.location)
    const button = REVERSE_KEY_MAP.value[k]
    if (!button) return
    e.preventDefault()
    if (e.type === 'keydown') {
      if (e.repeat) return
      const wasHeld = heldGuestButtons.has(button)
      heldGuestButtons.add(button)
      if (!wasHeld) {
        if (typeof rtc.sendInputState === 'function') {
          sendGuestInputSnapshot({ reliable: true, unreliable: true })
        } else {
          rtc.sendData({ type: 'input', action: 'down', button })
        }
        ensureInputHeartbeat()
      }
    } else {
      const removed = heldGuestButtons.delete(button)
      if (removed) {
        if (typeof rtc.sendInputState === 'function') {
          sendGuestInputSnapshot({ reliable: true, unreliable: true })
        } else {
          rtc.sendData({ type: 'input', action: 'up', button })
        }
      }
      if (heldGuestButtons.size === 0) stopInputHeartbeat()
    }
  }

  function guestButtonInterceptor(action, button) {
    if (!isRoomMode.value) return false
    if (!signalMe.value || signalMe.value.isHost) return false
    if (!canGuestPlay.value || blockingOverlayOpen.value) {
      releaseAllGuestHeldButtons()
      return true
    }
    if (action === 'down') {
      heldGuestButtons.add(button)
      ensureInputHeartbeat()
    } else if (action === 'up') {
      heldGuestButtons.delete(button)
      if (heldGuestButtons.size === 0) stopInputHeartbeat()
    }
    if (typeof rtc?.sendInputState === 'function') {
      sendGuestInputSnapshot({ reliable: true, unreliable: true })
    } else {
      rtc?.sendData({ type: 'input', action, button })
    }
    return true
  }

  function onFocusIn(e) {
    if (isGuestMode.value && isEditableEventTarget(e.target)) {
      releaseAllGuestHeldButtons()
    }
  }

  function bindGuestKeyHandlers() {
    if (guestKeysBound) return
    guestKeysBound = true
    document.addEventListener('keydown', guestKeyHandler, true)
    document.addEventListener('keyup', guestKeyHandler, true)
    if (!focusInBound && typeof document.addEventListener === 'function') {
      focusInBound = true
      document.addEventListener('focusin', onFocusIn, true)
    }
  }

  function unbindGuestKeyHandlers() {
    if (guestKeysBound) {
      document.removeEventListener('keydown', guestKeyHandler, true)
      document.removeEventListener('keyup', guestKeyHandler, true)
      guestKeysBound = false
    }
    if (focusInBound) {
      document.removeEventListener('focusin', onFocusIn, true)
      focusInBound = false
    }
  }

  watch(canGuestPlay, (allowed) => {
    if (allowed) return
    releaseAllGuestHeldButtons({ forceSend: true })
    clearGuestControlLocks()
    releaseHeldNetplayP2Buttons()
  })

  watch(roomAllowPlay, (allowed) => {
    if (allowed) return
    releaseAllGuestHeldButtons({ forceSend: true })
    clearGuestControlLocks()
    releaseHeldNetplayP2Buttons()
  })

  watch(blockingOverlayOpen, (open) => {
    if (open && isGuestMode.value) {
      releaseAllGuestHeldButtons({ forceSend: true })
    }
  })

  watch(() => signalMe.value?.isHost, (isHost, wasHost) => {
    if (isHost !== wasHost) {
      releaseAllGuestHeldButtons({ forceSend: false })
      releaseHeldNetplayP2Buttons()
      clearGuestControlLocks()
    }
    if (!isHost) {
      disposeHostCaptureStream()
    }
  }, { flush: 'sync' })

  watch(
    () => route?.query?.room,
    (nextRoom) => {
      const normalized = normalizeRoomCode(nextRoom) || null
      if (normalized && normalized !== activeRoomCode.value) {
        activeRoomCode.value = normalized
      }
    },
  )

  async function refreshTicketAndReconnect(targetSignal) {
    if (refreshingTicket || roomClosed.value || isUnmounted()) return
    if (ticketRefreshAttempts >= MAX_TICKET_REFRESH_ATTEMPTS) {
      fatalError.value = '联机凭证多次失效，请返回大厅重新进入'
      return
    }
    refreshingTicket = true
    ticketRefreshAttempts += 1
    connectionStatus.value = '联机凭证已过期，正在重新获取…'
    try {
      const code = roomCode.value
      const pw = readRoomPassword(code)
      const res = await api.roomJoin(code, pw)
      if (signal !== targetSignal || isUnmounted() || roomClosed.value) return
      const nextTicket = res?.ticket || ''
      const nextRoom = res?.room || res
      if (nextRoom) roomInfo.value = nextRoom
      if (nextTicket) {
        writeRoomTicket(code, nextTicket)
        targetSignal.setTicket?.(nextTicket)
      }
      targetSignal.connect?.()
    } catch (err) {
      if (signal !== targetSignal || isUnmounted()) return
      if (
        err?.code === 'room_password_required'
        || err?.code === 'bad_room_password'
        || (err?.status === 401 && err?.data?.needsPassword)
      ) {
        const hadPw = Boolean(readRoomPassword(roomCode.value))
        promptRoomPassword(hadPw ? (err?.message || '房间密码已变更，请重新输入') : '')
      } else if (err?.code === 'room_closed' || err?.code === 'room_not_found' || err?.status === 410 || err?.status === 404) {
        enterRoomClosedState('这个房间已经结束啦')
      } else {
        fatalError.value = formatRoomApiError(err, '重新获取联机凭证失败')
      }
    } finally {
      refreshingTicket = false
    }
  }

  function enterRoomClosedState(message = '这个房间已经结束啦') {
    if (roomClosed.value) return
    roomClosed.value = true
    clearRoomTicket(roomCode.value)
    clearRoomJoinCache(roomCode.value)
    releaseAllGuestHeldButtons({ forceSend: false })
    clearGuestControlLocks()
    releaseHeldNetplayP2Buttons()
    clearRemoteStream()
    teardownActiveSignalAndRtc()
    connectionStatus.value = '房间已关闭'
    fatalError.value = message
    toast.info('房间已关闭')
    clearRoomClosedTimer()
    roomClosedTimer = setTimeout(() => {
      roomClosedTimer = null
      if (!isUnmounted()) router.push('/rooms')
    }, 1500)
  }

  function setupRoom() {
    clearRoomClosedTimer()
    roomClosed.value = false
    teardownActiveSignalAndRtc()
    const code = roomCode.value
    const ticket = readRoomTicket(code)
    const currentSignal = useRoomSignal({ code, ticket })
    signal = currentSignal

    const currentRtc = useWebRTC({
      signal: currentSignal,
      onRemoteStream: (stream) => {
        if (rtc !== currentRtc) return
        attachRemoteStream(stream)
      },
      onInputState: (data, fromPeerId) => {
        if (rtc !== currentRtc) return
        if (!isHostMode.value || !isAuthorizedP2Sender(fromPeerId)) return
        applyP2InputState(fromPeerId, data?.seq, data?.buttons)
      },
      onDataMessage: (data, fromPeerId) => {
        if (rtc !== currentRtc) return
        if (!isHostMode.value || !isAuthorizedP2Sender(fromPeerId)) return
        if (data?.type === 'input-state') {
          applyP2InputState(fromPeerId, data.seq, data.buttons)
        } else if (data?.type === 'input' && data.button) {
          dispatchP2Button(data.action, data.button)
        }
      },
      onControlPulse: (message, fromPeerId) => {
        if (rtc !== currentRtc) return
        if (!isHostMode.value || !isAuthorizedP2Sender(fromPeerId) || !booted.value || !isArcade.value) return
        startMappedPulse('p2', player2KeyMap.value, message?.button)
      },
      onLatency: (rttMs, peerId) => {
        if (rtc !== currentRtc) return
        if (peerId && Number.isFinite(rttMs)) {
          peerLatencies[peerId] = rttMs
        }
      },
      onPeerFailure: (peerId) => {
        if (rtc !== currentRtc) return
        if (peerId) delete peerLatencies[peerId]
        if (signalMe.value?.isHost && signalPeers[peerId]) {
          pendingGuestIds.delete(peerId)
          if (!p2SeatManaged.value || peerId === p2PeerId.value) {
            releaseHeldNetplayP2Buttons()
          }
          connectionStatus.value = '连接中断，正在重试…'
          scheduleGuestReconnect(peerId)
        } else if (!signalMe.value?.isHost) {
          controlsChannelOpen.value = false
          releaseAllGuestHeldButtons({ forceSend: false })
          clearGuestControlLocks()
          clearRemoteStream()
          connectionStatus.value = hasTurnRelay.value
            ? '连接中断，等待房主重连…'
            : '直连受阻，等待房主重试（跨异地网络需配置 TURN 中继）'
        }
      },
      onStateChange: (s, peerId) => {
        if (rtc !== currentRtc) return
        if (s === 'connected' && isHostMode.value && peerId) clearGuestReconnect(peerId)
        const currentHostPeer = !isHostMode.value
          ? Object.values(signalPeers).find((p) => p?.isHost)
          : null
        const isStaleGuestHostPeer = Boolean(
          !isHostMode.value && peerId && currentHostPeer && peerId !== currentHostPeer.id,
        )
        if (s === 'controls:open' && !isStaleGuestHostPeer) controlsChannelOpen.value = true
        if (
          s === 'controls:close'
          || s === 'dc:close'
          || s === 'disconnected'
          || s === 'failed'
          || s === 'closed'
          || s === 'ice:disconnected'
          || s === 'ice:failed'
          || s === 'ice:closed'
        ) {
          if (peerId) delete peerLatencies[peerId]
          if (!isHostMode.value && !isStaleGuestHostPeer) {
            controlsChannelOpen.value = false
            releaseAllGuestHeldButtons({ forceSend: false })
            clearGuestControlLocks()
          }
          if (
            isHostMode.value
              ? (!peerId || !p2SeatManaged.value || peerId === p2PeerId.value)
              : !isStaleGuestHostPeer
          ) {
            releaseHeldNetplayP2Buttons()
          }
        }

        if (s === 'connected' || s === 'dc:open' || s === 'controls:open') {
          if (!isStaleGuestHostPeer) connectionStatus.value = '已连接'
        } else if (s === 'connecting' || s === 'new') {
          if (!isHostMode.value && !isStaleGuestHostPeer) connectionStatus.value = '握手中…'
        } else if (s === 'disconnected' || s === 'ice:disconnected') {
          if (!isHostMode.value && !isStaleGuestHostPeer) {
            connectionStatus.value = '网络波动，正在尝试恢复…'
          }
        } else if (s === 'failed' || s === 'closed') {
          if (!isHostMode.value && !isStaleGuestHostPeer) {
            connectionStatus.value = '连接断开'
          } else if (isHostMode.value && Object.keys(peerLatencies).length === 0) {
            connectionStatus.value = '等待好友连接…'
          }
        }
      },
    })
    rtc = currentRtc

    const isStale = () => signal !== currentSignal || rtc !== currentRtc

    currentSignal.on('welcome', (msg) => {
      if (isStale()) return
      ticketRefreshAttempts = 0
      hasTurnRelay.value = Array.isArray(msg.iceServers) && msg.iceServers.some((s) => {
        const urls = Array.isArray(s?.urls) ? s.urls : [s?.urls]
        return urls.some((u) => typeof u === 'string' && /^turns?:/i.test(u))
      })
      currentRtc.setIceServers?.(msg.iceServers)
      signalMe.value = { peerId: msg.peerId, isHost: msg.isHost }
      for (const key of Object.keys(signalPeers)) delete signalPeers[key]
      for (const p of (msg.peers || [])) signalPeers[p.id] = p
      signalChat.value = Array.isArray(msg.chat) ? [...msg.chat] : []
      syncRoomSeatFromMessage(msg)
      syncViewerCountToRtc()
      // Keep RoomPanel collapsed by default on mobile phones (narrow or short landscape)
      // so it never covers the game screen on entry.
      showRoom.value = typeof window !== 'undefined'
        ? (window.innerWidth >= 768 && window.innerHeight > 500)
        : true
      if (msg.isHost) {
        for (const p of (msg.peers || [])) {
          if (!p.isHost && p.id !== msg.peerId) queueGuestInvite(p.id)
        }
      } else if (!hasHostInRoom.value) {
        connectionStatus.value = '房主尚未连接，进入房间后将自动开始推流…'
      } else {
        connectionStatus.value = '已进入房间，等待房主推流…'
      }
    })
    currentSignal.on('peer-joined', (msg) => {
      if (isStale()) return
      signalPeers[msg.peer.id] = msg.peer
      syncRoomSeatFromMessage(msg)
      syncViewerCountToRtc()
      if (signalMe.value?.isHost && msg.peer && !msg.peer.isHost) {
        queueGuestInvite(msg.peer.id)
      } else if (!signalMe.value?.isHost && msg.peer?.isHost) {
        connectionStatus.value = '房主已就位，正在建立画面连接…'
      }
    })
    currentSignal.on('peer-left', (msg) => {
      if (isStale()) return
      clearGuestReconnect(msg.peerId)
      pendingGuestIds.delete(msg.peerId)
      peerLastInputSeq.delete(msg.peerId)
      delete signalPeers[msg.peerId]
      delete peerLatencies[msg.peerId]
      const wasActiveP2 = !p2SeatManaged.value || msg.peerId === p2PeerId.value
      syncRoomSeatFromMessage(msg)
      syncViewerCountToRtc()
      currentRtc?.closePeer(msg.peerId)
      const lostHost = msg.wasHost && !signalMe.value?.isHost
      if (lostHost) {
        controlsChannelOpen.value = false
        releaseAllGuestHeldButtons({ forceSend: false })
        clearGuestControlLocks()
        releaseHeldNetplayP2Buttons()
        clearRemoteStream()
        const tip = msg.reconnecting ? '房主暂时离线，等待重连…' : '房主已离开房间'
        notify(tip, 'info')
        connectionStatus.value = msg.reconnecting ? '等待房主回来…' : '房主已离开，房间暂空'
      } else if (signalMe.value?.isHost && wasActiveP2) {
        releaseHeldNetplayP2Buttons()
      }
    })
    currentSignal.on('seat-updated', (msg) => {
      if (isStale()) return
      const prevP2 = p2PeerId.value
      syncRoomSeatFromMessage(msg)
      if (!signalMe.value?.isHost && prevP2 !== p2PeerId.value) {
        if (p2PeerId.value === signalMe.value?.peerId) {
          notify('你已接管 2P 控制权', 'success')
        } else if (prevP2 === signalMe.value?.peerId) {
          releaseAllGuestHeldButtons({ forceSend: true })
          notify('已切换为观战模式', 'info')
        }
      }
    })
    currentSignal.on('chat', (msg) => {
      if (isStale()) return
      signalChat.value.push({ from: msg.from, fromName: msg.fromName, text: msg.text, at: msg.at })
      if (!showRoom.value && msg.from !== signalMe.value?.peerId) {
        unreadChatCount.value += 1
        const sender = msg.fromName || '玩家'
        const rawText = String(msg.text || '')
        const snippet = rawText.length > 20 ? `${rawText.slice(0, 20)}…` : rawText
        toast.info(`${sender}：${snippet}`, { key: `room-chat-${msg.from || 'peer'}-${signalChat.value.length}` })
      }
    })
    currentSignal.on('offer', async (msg) => {
      if (isStale()) return
      // Defense in depth: only accept WebRTC offers from the room host.
      const sender = signalPeers[msg.from]
      if (sender && !sender.isHost) return
      if (signalMe.value?.isHost) return
      await currentRtc.handleOffer(msg.from, msg.sdp, msg.negotiationId)
    })
    currentSignal.on('answer', async (msg) => {
      if (isStale()) return
      await currentRtc.handleAnswer(msg.from, msg.sdp, msg.negotiationId)
    })
    currentSignal.on('ice', async (msg) => {
      if (isStale()) return
      await currentRtc.handleIce(msg.from, msg.candidate, msg.negotiationId)
    })
    currentSignal.on('room-closed', () => {
      if (isStale()) return
      enterRoomClosedState('这个房间已经结束啦')
    })
    currentSignal.on('ticket-invalid', () => {
      if (isStale()) return
      signalConnected.value = false
      controlsChannelOpen.value = false
      releaseAllGuestHeldButtons({ forceSend: false })
      clearGuestControlLocks()
      releaseHeldNetplayP2Buttons()
      clearRemoteStream()
      refreshTicketAndReconnect(currentSignal)
    })
    currentSignal.on('forbidden', (evt) => {
      if (isStale()) return
      signalConnected.value = false
      controlsChannelOpen.value = false
      clearRoomTicket(roomCode.value)
      if (evt?.reason === 'password-changed') {
        clearRoomPassword(roomCode.value)
        promptRoomPassword('房间密码已变更，请重新输入')
      } else if (evt?.reason === 'guest-play-disabled') {
        fatalError.value = '管理员已关闭游客联机，请先登录'
      } else {
        promptRoomPassword('无权进入房间，请重新输入密码或登录')
      }
    })
    currentSignal.on('rate-limited', () => {
      if (isStale()) return
      toast.error('操作过快，请稍后再试', { key: 'room-rate-limited' })
      connectionStatus.value = '发送过快，稍后重连…'
    })
    currentSignal.on('room-full', () => {
      if (isStale()) return
      teardownActiveSignalAndRtc()
      fatalError.value = '房间已满（最多 8 人），请稍后再试'
    })
    currentSignal.on('account-disabled', () => {
      if (isStale()) return
      teardownActiveSignalAndRtc()
      fatalError.value = '当前账号已被禁用，无法继续联机'
    })
    currentSignal.on('slow-client', () => {
      if (isStale()) return
      connectionStatus.value = '网络较慢，正在重新连接…'
    })
    currentSignal.on('error', (msg) => {
      if (isStale()) return
      if (msg.reason === 'bad-password' || msg.reason === 'password-changed') {
        const hadPw = Boolean(readRoomPassword(roomCode.value))
        clearRoomTicket(roomCode.value)
        if (msg.reason === 'password-changed') clearRoomPassword(roomCode.value)
        promptRoomPassword(hadPw ? '房间密码错误，请重新输入' : '')
        return
      }
      if (
        msg.reason === 'ticket-required'
        || msg.reason === 'ticket-expired'
        || msg.reason === 'invalid-ticket'
        || msg.reason === 'ticket-identity-mismatch'
      ) {
        refreshTicketAndReconnect(currentSignal)
        return
      }
      if (msg.reason === 'room-closed') {
        enterRoomClosedState('这个房间已经结束啦')
        return
      }
      fatalError.value = mapSignalErrorReason(msg.reason)
    })
    currentSignal.on('superseded', () => {
      if (isStale()) return
      signalConnected.value = false
      controlsChannelOpen.value = false
      pendingGuestIds.clear()
      clearAllGuestReconnects()
      releaseAllGuestHeldButtons({ forceSend: false })
      currentRtc?.close()
      clearRemoteStream()
      clearGuestControlLocks()
      releaseHeldNetplayP2Buttons()
      fatalError.value = '当前标签页已被新连接接管'
    })
    currentSignal.on('closed', () => {
      if (isStale() || roomClosed.value) return
      signalConnected.value = false
      controlsChannelOpen.value = false
      for (const k of Object.keys(peerLatencies)) delete peerLatencies[k]
      pendingGuestIds.clear()
      clearAllGuestReconnects()
      releaseAllGuestHeldButtons({ forceSend: false })
      currentRtc?.close()
      clearRemoteStream()
      connectionStatus.value = '信令断开，正在重新连接…'
      clearGuestControlLocks()
      releaseHeldNetplayP2Buttons()
    })

    currentSignal.connect()
    stopSignalWatch = watch(currentSignal.connected, (v) => {
      if (signal === currentSignal) signalConnected.value = v
    })
  }

  async function applyJoinedRoom(room, ticket = '') {
    if (ticket) writeRoomTicket(roomCode.value, ticket)
    roomPasswordRequired.value = false
    roomClosed.value = false
    roomInfo.value = room
    let locked = null
    try {
      locked = await api.romBuild(room.romBuildId)
    } catch {
      // Spectators stream the host canvas and do not need protected ROM bytes.
    }
    const found = {
      id: room.romId,
      userId: room.romUserId ?? null,
      title: room.romTitle,
      platform: room.romPlatform,
      setName: room.romSetName,
      setNameNormalized: room.romSetName,
      versionLabel: room.romVersionLabel,
      variantKind: room.romVariantKind,
      buildId: room.romBuildId,
      coreName: room.coreName,
      coreVersion: room.coreVersion,
      coreArtifactFingerprint: room.coreArtifactFingerprint,
      activeBuild: locked?.build ?? null,
    }
    return found
  }

  async function handleJoinRoomMeta() {
    const code = roomCode.value
    const cached = readRoomJoinCache(code)
    const cachedTicket = cached?.ticket || readRoomTicket(code)
    if (cached?.room && cachedTicket) {
      clearRoomJoinCache(code)
      return applyJoinedRoom(cached.room, cachedTicket)
    }

    const pw = readRoomPassword(code)
    const res = await api.roomJoin(code, pw)
    const room = res?.room || res
    const ticket = res?.ticket || ''
    return applyJoinedRoom(room, ticket)
  }

  async function submitDirectRoomPassword(onJoined) {
    const pw = roomPasswordDraft.value
    if (!pw || roomPasswordBusy.value || !roomCode.value) return
    roomPasswordBusy.value = true
    roomPasswordError.value = ''
    try {
      const res = await api.roomJoin(roomCode.value, pw)
      const room = res?.room || res
      const ticket = res?.ticket || ''
      writeRoomPassword(roomCode.value, pw)
      if (ticket) writeRoomTicket(roomCode.value, ticket)
      roomPasswordRequired.value = false
      fatalError.value = null
      const found = await applyJoinedRoom(room, ticket)
      onJoined?.(found)
      setupRoom()
      bindGuestKeyHandlers()
    } catch (err) {
      roomPasswordError.value = formatRoomApiError(err, '房间密码不正确')
    } finally {
      roomPasswordBusy.value = false
    }
  }

  async function startSoloCoopRoom() {
    if (isRoomMode.value || !netplayEnabled.value) return
    if (!isAuthed?.value) {
      const ok = await dialog.confirm({
        title: '需登录后邀好友',
        message: '创建联机房间需要先登录，跳转后当前未保存的游戏进度将会丢失。确定前往登录吗？',
        confirmText: '去登录',
        cancelText: '继续游玩',
      })
      if (!ok) return
      const redirectPath = route?.fullPath || route?.path || `/play/${romMeta.value?.id}`
      router.push({ path: '/auth', query: { redirect: redirectPath, reason: 'coop' } })
      return
    }
    if (creatingSoloRoom.value || !romMeta.value?.id) return
    creatingSoloRoom.value = true
    try {
      await flushProgressBeforeExit().catch(() => {})
      const hostUsername = authUser?.value?.username || '玩家'
      const roomName = `${hostUsername} 的 ${displayName.value}`.slice(0, 60)
      const created = await api.roomCreate({
        name: roomName,
        romId: Number(romMeta.value.id),
        isPublic: true,
        allowPlay: true,
      })
      if (!created?.code) throw new Error('创建房间失败')

      const liveBlob = await Promise.resolve(portalRef.value?.captureCoverBlob?.()).catch(() => null)
      pendingSoloShareHandoff = {
        sourceInstanceId: playerInstanceId,
        code: created.code,
        roomName: created.name || roomName,
        hostUsername,
        hasPassword: Boolean(created.hasPassword),
        hasVacantP2: true,
        previewBlob: liveBlob || null,
        at: Date.now(),
      }

      const nextLocation = {
        path: route?.path || `/play/${romMeta.value.id}`,
        query: { ...(route?.query || {}), room: created.code },
      }
      if (typeof router?.replace === 'function') {
        await router.replace(nextLocation)
      } else if (typeof router?.push === 'function') {
        await router.push(nextLocation)
      }

      await nextTick()
      if (!isUnmounted()) {
        roomInfo.value = {
          ...(roomInfo.value || {}),
          ...created,
          roomCode: created.code,
          romId: Number(romMeta.value.id),
          allowPlay: true,
        }
        inPlaceSoloHostPromotion = Boolean(rom.value && biosReady.value)
        signalMe.value = { peerId: signalMe.value?.peerId || 'host-local', isHost: true }
        activeRoomCode.value = normalizeRoomCode(created.code)
        setupRoom()
        bindGuestKeyHandlers()
        if (booted.value && typeof portalRef.value?.reboot === 'function') {
          const stateSnapshot = await Promise.resolve(portalRef.value?.saveState?.()).catch(() => null)
          await Promise.resolve(
            portalRef.value.reboot({
              retroarchConfig: retroarchConfig.value,
              sram: initialSram.value,
              state: stateSnapshot,
            }),
          ).catch(() => {})
          disposeHostCaptureStream()
          for (const p of Object.values(signalPeers)) {
            if (p && !p.isHost && p.id !== signalMe.value?.peerId) queueGuestInvite(p.id)
          }
          drainPendingGuestInvites()
        }
        pendingSoloShareHandoff = null
        openShareCard({
          mode: 'room',
          roomCode: created.code,
          roomName: created.name || roomName,
          hostUsername,
          hasPassword: Boolean(created.hasPassword),
          hasVacantP2: true,
          previewBlob: liveBlob || null,
        })
      }
    } catch (err) {
      notify(formatRoomApiError(err, '创建房间失败'), 'error')
    } finally {
      creatingSoloRoom.value = false
    }
  }

  function consumePendingSoloShareHandoff() {
    if (
      pendingSoloShareHandoff
      && pendingSoloShareHandoff.sourceInstanceId !== playerInstanceId
      && pendingSoloShareHandoff.code === roomCode.value
      && Date.now() - pendingSoloShareHandoff.at < 15_000
    ) {
      const handoff = pendingSoloShareHandoff
      pendingSoloShareHandoff = null
      return handoff
    }
    return null
  }

  function consumeInPlaceSoloHostPromotion() {
    const val = inPlaceSoloHostPromotion
    inPlaceSoloHostPromotion = false
    return val
  }

  function leaveRoom() {
    clearRoomClosedTimer()
    clearRoomPassword(roomCode.value)
    clearRoomTicket(roomCode.value)
    clearRoomJoinCache(roomCode.value)
    releaseAllGuestHeldButtons({ forceSend: true })
    teardownActiveSignalAndRtc({ sendLeave: true })
  }

  function retryRoomConnection() {
    ticketRefreshAttempts = 0
    fatalError.value = null
    roomClosed.value = false
    if (roomCode.value) {
      setupRoom()
      bindGuestKeyHandlers()
    }
  }

  function resetForRomChange() {
    releaseAllGuestHeldButtons({ forceSend: false })
    releaseHeldNetplayP2Buttons()
    clearGuestControlLocks()
    controlsChannelOpen.value = false
    pendingGuestIds.clear()
    clearAllGuestReconnects()
    peerLastInputSeq.clear()
    disposeHostCaptureStream()
  }

  function disposeRoom() {
    clearRoomClosedTimer()
    releaseAllGuestHeldButtons({ forceSend: false })
    releaseHeldNetplayP2Buttons()
    clearGuestControlLocks()
    controlsChannelOpen.value = false
    unbindGuestKeyHandlers()
    clearAllGuestReconnects()
    disposeHostCaptureStream()
    teardownActiveSignalAndRtc()
  }

  return {
    activeRoomCode,
    roomCode,
    isRoomMode,
    creatingSoloRoom,
    roomClosed,
    unreadChatCount,
    signalConnected,
    signalMe,
    signalPeers,
    peerLatencies,
    signalChat,
    roomInfo,
    p2PeerId,
    p2SeatManaged,
    roomAllowPlay,
    isHostMode,
    isGuestMode,
    canGuestPlay,
    hasHostInRoom,
    primaryRoomPingMs,
    hasTurnRelay,
    remoteStreamActive,
    remoteStreamPlaying,
    isMuted,
    controlsChannelOpen,
    connectionStatus,
    roomPasswordRequired,
    roomPasswordDraft,
    roomPasswordError,
    roomPasswordBusy,
    pingQualityClass,
    readRoomPassword,
    writeRoomPassword,
    clearRoomPassword,
    readRoomTicket,
    writeRoomTicket,
    clearRoomTicket,
    setupRoom,
    leaveRoom,
    disposeRoom,
    resetForRomChange,
    handleJoinRoomMeta,
    submitDirectRoomPassword,
    startSoloCoopRoom,
    clearRemoteStream,
    disposeHostCaptureStream,
    queueGuestInvite,
    drainPendingGuestInvites,
    onVideoPlaying,
    unmuteRemote,
    setRemoteVideoMuted,
    guestKeyHandler,
    guestButtonInterceptor,
    bindGuestKeyHandlers,
    releaseAllGuestHeldButtons,
    releaseHeldNetplayP2Buttons,
    consumePendingSoloShareHandoff,
    consumeInPlaceSoloHostPromotion,
    clearUnreadChat,
    retryRoomConnection,
    promptRoomPassword,
    sendChat: (text) => signal?.sendChat(text),
    assignP2: (peerId) => signal?.assignP2?.(peerId),
    claimP2: () => signal?.claimP2?.(),
    releaseP2: () => signal?.releaseP2?.(),
    sendControlPulse: (button) => rtc?.sendControlPulse(button),
    getSignal: () => signal,
    getRtc: () => rtc,
  }
}
