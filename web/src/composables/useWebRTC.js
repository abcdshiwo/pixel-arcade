// RTCPeerConnection wrapper for host↔guest video/audio plus separate data
// channels for realtime input and acknowledged toolbar controls. The signaling
// layer (useRoomSignal) is injected so SDP offers/answers/ICE candidates travel
// through our own server.
//
// Host: calls startCall(peerId, stream) to offer media + both channels.
// Guest: listens passively — handleOffer creates a PC answering the host,
//        exposing the incoming stream via onRemoteStream and DC msgs via
//        onDataMessage.

const DEFAULT_ICE_SERVERS = [
  { urls: 'stun:stun.l.google.com:19302' },
  { urls: 'stun:stun.cloudflare.com:3478' },
]
const MAX_PENDING_ICE_CANDIDATES = 256
const MAX_HANDLED_CONTROL_IDS = 256
const DEFAULT_ANSWER_TIMEOUT_MS = 10_000
const DEFAULT_DISCONNECT_GRACE_MS = 7_000

const CONTROL_BUTTONS = new Set(['select', 'start'])
const DEFAULT_CONTROL_ACK_TIMEOUT_MS = 250
const DEFAULT_CONTROL_MAX_ATTEMPTS = 3
const DEFAULT_PING_INTERVAL_MS = 2_000
const INVALID_MESSAGE = Symbol('invalid-message')
let fallbackControlEpoch = 0
let negotiationSequence = 0

function createSessionNegotiationEpoch() {
  try {
    if (typeof globalThis.crypto?.randomUUID === 'function') {
      return `s${globalThis.crypto.randomUUID().replace(/-/g, '').slice(0, 12)}`
    }
  } catch {}
  return `s${Math.random().toString(36).slice(2, 10)}${Math.random().toString(36).slice(2, 6)}`
}

export function resolveVideoEncodingProfile(viewerCount = 1) {
  const count = Number.isFinite(viewerCount) ? Math.max(1, Math.floor(viewerCount)) : 1
  if (count <= 1) {
    return { maxBitrate: 3_000_000, maxFramerate: 60, degradationPreference: 'maintain-framerate' }
  }
  if (count <= 3) {
    return { maxBitrate: 2_000_000, maxFramerate: 60, degradationPreference: 'maintain-framerate' }
  }
  return { maxBitrate: 1_200_000, maxFramerate: 30, degradationPreference: 'maintain-framerate' }
}

function defaultCreateControlEpoch() {
  try {
    if (typeof globalThis.crypto?.randomUUID === 'function') {
      return globalThis.crypto.randomUUID()
    }
  } catch {}
  fallbackControlEpoch += 1
  return `${Date.now().toString(36)}-${fallbackControlEpoch.toString(36)}`
}

function positiveNumber(value, fallback) {
  return Number.isFinite(value) && value > 0 ? value : fallback
}

function positiveInteger(value, fallback) {
  return Number.isInteger(value) && value > 0 ? value : fallback
}

function parsedMessage(event) {
  try { return JSON.parse(event.data) } catch { return INVALID_MESSAGE }
}

function validControlId(id) {
  if (typeof id !== 'string' || id.length === 0 || id.length > 256) return false
  const separator = id.lastIndexOf(':')
  if (separator <= 0 || separator === id.length - 1) return false
  return id.slice(0, separator).trim().length > 0
    && /^[1-9]\d*$/.test(id.slice(separator + 1))
}

function normalizeNegotiationId(value) {
  if (typeof value !== 'string' || value.length === 0 || value.length > 128) return null
  return value
}

export function compareNegotiationIds(left, right) {
  if (left === right) return 0
  const a = /^([a-zA-Z0-9]+)-(\d+)$/.exec(left || '')
  const b = /^([a-zA-Z0-9]+)-(\d+)$/.exec(right || '')
  if (!a || !b) return null
  // Same monotonic session epoch: compare sequence directly (immune to clock rollback).
  if (a[1] === b[1]) {
    const as = Number(a[2]); const bs = Number(b[2])
    if (as !== bs) return as < bs ? -1 : 1
    return 0
  }
  // Legacy numeric-timestamp IDs from older clients.
  if (/^\d+$/.test(a[1]) && /^\d+$/.test(b[1])) {
    const at = Number(a[1]); const bt = Number(b[1])
    if (at !== bt) return at < bt ? -1 : 1
    const as = Number(a[2]); const bs = Number(b[2])
    if (as !== bs) return as < bs ? -1 : 1
    return 0
  }
  // Different random session epochs (e.g., host refreshed): treat as incomparable.
  return null
}

function rememberBoundedId(set, id, maxSize = MAX_HANDLED_CONTROL_IDS) {
  if (set.has(id)) return false
  set.add(id)
  if (set.size > maxSize) {
    const oldest = set.values().next().value
    if (oldest !== undefined) set.delete(oldest)
  }
  return true
}

function normalizeTurnIceServers(servers) {
  if (!Array.isArray(servers)) return []
  const normalized = []
  for (const server of servers) {
    if (!server || typeof server !== 'object' || Array.isArray(server)) continue
    const rawUrls = Array.isArray(server.urls) ? server.urls : [server.urls]
    const urls = rawUrls.filter((url) => (
      typeof url === 'string' && /^(?:turn|turns):[^\s]+$/i.test(url)
    ))
    if (
      urls.length === 0
      || typeof server.username !== 'string'
      || !server.username
      || typeof server.credential !== 'string'
      || !server.credential
    ) continue
    normalized.push({
      urls: Array.isArray(server.urls) ? urls : urls[0],
      username: server.username,
      credential: server.credential,
    })
  }
  return normalized
}

export function useWebRTC({
  signal,
  onRemoteStream,
  onDataMessage,
  onInputState,
  onControlPulse,
  onLatency,
  onStateChange,
  onPeerFailure,
  answerTimeoutMs = DEFAULT_ANSWER_TIMEOUT_MS,
  disconnectGraceMs = DEFAULT_DISCONNECT_GRACE_MS,
  controlAckTimeoutMs = DEFAULT_CONTROL_ACK_TIMEOUT_MS,
  controlMaxAttempts = DEFAULT_CONTROL_MAX_ATTEMPTS,
  pingIntervalMs = DEFAULT_PING_INTERVAL_MS,
  createControlEpoch = defaultCreateControlEpoch,
}) {
  const ackTimeoutMs = positiveNumber(controlAckTimeoutMs, DEFAULT_CONTROL_ACK_TIMEOUT_MS)
  const answerWaitMs = positiveNumber(answerTimeoutMs, DEFAULT_ANSWER_TIMEOUT_MS)
  const disconnectWaitMs = positiveNumber(disconnectGraceMs, DEFAULT_DISCONNECT_GRACE_MS)
  const maxControlAttempts = positiveInteger(controlMaxAttempts, DEFAULT_CONTROL_MAX_ATTEMPTS)
  const rttIntervalMs = positiveNumber(pingIntervalMs, DEFAULT_PING_INTERVAL_MS)
  const nowMs = () => (typeof performance !== 'undefined' && typeof performance.now === 'function' ? performance.now() : Date.now())
  const negotiationEpoch = createSessionNegotiationEpoch()
  let currentViewerCount = 1
  let inputStateSeq = 0

  function createNegotiationId() {
    negotiationSequence += 1
    return `${negotiationEpoch}-${negotiationSequence}`
  }

  // peerId → channel state and reliability bookkeeping for that peer.
  const peers = new Map()
  const pendingIceCandidates = new Map()
  let iceServers = [...DEFAULT_ICE_SERVERS]

  function applySenderEncoding(sender, viewerCount = currentViewerCount) {
    if (!sender || typeof sender.getParameters !== 'function' || typeof sender.setParameters !== 'function') return
    if (sender.track && sender.track.kind !== 'video') return
    const profile = resolveVideoEncodingProfile(viewerCount)
    try {
      const params = sender.getParameters() || {}
      const encodings = Array.isArray(params.encodings) && params.encodings.length > 0
        ? params.encodings.map((enc) => ({ ...enc }))
        : [{}]
      encodings[0].maxBitrate = profile.maxBitrate
      encodings[0].maxFramerate = profile.maxFramerate
      encodings[0].priority = 'high'
      encodings[0].networkPriority = 'high'
      const nextParams = {
        ...params,
        encodings,
        degradationPreference: profile.degradationPreference,
      }
      Promise.resolve(sender.setParameters(nextParams)).catch(() => {
        // Fallback for browsers rejecting optional priority/degradation fields.
        try {
          const fallbackEnc = encodings.map((enc) => {
            const copy = { ...enc }
            delete copy.priority
            delete copy.networkPriority
            return copy
          })
          Promise.resolve(sender.setParameters({ ...params, encodings: fallbackEnc })).catch(() => {})
        } catch {}
      })
    } catch {}
  }

  function applyVideoEncodingToEntry(entry, viewerCount = currentViewerCount) {
    if (!entry?.isInitiator || !entry.pc || typeof entry.pc.getSenders !== 'function') return
    try {
      for (const sender of entry.pc.getSenders() || []) {
        if (sender?.track?.kind === 'video') {
          applySenderEncoding(sender, viewerCount)
        }
      }
    } catch {}
  }

  function updateViewerCount(count) {
    const next = Number.isFinite(count) ? Math.max(1, Math.floor(count)) : 1
    if (next === currentViewerCount) return
    currentViewerCount = next
    for (const entry of peers.values()) {
      if (isCurrentEntry(entry) && entry.isInitiator) {
        applyVideoEncodingToEntry(entry, currentViewerCount)
      }
    }
  }

  function isCurrentEntry(entry) {
    return !entry.closed && peers.get(entry.peerId) === entry
  }

  function setIceServers(servers) {
    iceServers = [...DEFAULT_ICE_SERVERS, ...normalizeTurnIceServers(servers)]
  }

  function clearAnswerTimer(entry) {
    if (!entry.answerTimer) return
    clearTimeout(entry.answerTimer)
    entry.answerTimer = null
  }

  function clearDisconnectTimer(entry) {
    if (!entry.disconnectTimer) return
    clearTimeout(entry.disconnectTimer)
    entry.disconnectTimer = null
  }

  function clearPingTimer(entry) {
    if (!entry.pingTimer) return
    clearInterval(entry.pingTimer)
    entry.pingTimer = null
  }

  function sendPingFrame(entry, dc) {
    if (!isCurrentEntry(entry) || entry.controlsDc !== dc || dc.readyState !== 'open') {
      clearPingTimer(entry)
      return
    }
    try {
      dc.send(JSON.stringify({ type: 'ping', ts: nowMs() }))
    } catch {}
  }

  function startPingTimer(entry, dc) {
    clearPingTimer(entry)
    if (typeof onLatency !== 'function') return
    sendPingFrame(entry, dc)
    entry.pingTimer = setInterval(() => {
      sendPingFrame(entry, dc)
    }, rttIntervalMs)
  }

  function failPeer(entry, reason) {
    if (!isCurrentEntry(entry)) return
    const { peerId } = entry
    closePeer(peerId)
    try { onPeerFailure?.(peerId, reason) } catch {}
  }

  function armAnswerTimeout(entry) {
    clearAnswerTimer(entry)
    entry.answerTimer = setTimeout(() => {
      entry.answerTimer = null
      failPeer(entry, 'answer-timeout')
    }, answerWaitMs)
  }

  async function attemptIceRestart(entry) {
    if (!isCurrentEntry(entry) || !entry.isInitiator || entry.iceRestartAttempted) return false
    const { pc } = entry
    if (typeof pc.restartIce !== 'function' || typeof pc.createOffer !== 'function') return false
    entry.iceRestartAttempted = true
    entry.iceRestartSeq = (entry.iceRestartSeq || 0) + 1
    const restartNegId = entry.negotiationId
      ? `${entry.negotiationId}#r${entry.iceRestartSeq}`
      : createNegotiationId()
    try {
      pc.restartIce()
      const offer = await pc.createOffer({ iceRestart: true })
      if (!isCurrentEntry(entry)) return false
      await pc.setLocalDescription(offer)
      if (!isCurrentEntry(entry)) return false
      entry.pendingRestartNegotiationId = restartNegId
      if (signal.sendOffer(entry.peerId, offer, restartNegId) === false) {
        entry.pendingRestartNegotiationId = null
        return false
      }
      armAnswerTimeout(entry)
      return true
    } catch {
      entry.pendingRestartNegotiationId = null
      return false
    }
  }

  function armDisconnectTimeout(entry, reason) {
    if (entry.isInitiator && !entry.iceRestartAttempted) {
      attemptIceRestart(entry).catch(() => {})
    }
    if (entry.disconnectTimer) return
    entry.disconnectTimer = setTimeout(() => {
      entry.disconnectTimer = null
      failPeer(entry, reason)
    }, disconnectWaitMs)
  }

  function iceQueueKey(negotiationId = null) {
    return negotiationId || ''
  }

  function clearPeerIceCandidates(peerId) {
    pendingIceCandidates.delete(peerId)
  }

  function enqueueIceCandidate(peerId, candidate, negotiationId = null) {
    let pending = pendingIceCandidates.get(peerId)
    if (!pending) {
      pending = { total: 0, queues: new Map() }
      pendingIceCandidates.set(peerId, pending)
    }
    if (pending.total >= MAX_PENDING_ICE_CANDIDATES) return
    const key = iceQueueKey(negotiationId)
    let queue = pending.queues.get(key)
    if (!queue) {
      queue = []
      pending.queues.set(key, queue)
    }
    queue.push(candidate)
    pending.total += 1
  }

  function drainIceCandidates(entry) {
    if (!isCurrentEntry(entry) || !entry.remoteDescriptionReady) return Promise.resolve()
    if (entry.iceDrain) return entry.iceDrain

    entry.iceDrain = (async () => {
      const pending = pendingIceCandidates.get(entry.peerId)
      const queueKey = iceQueueKey(entry.negotiationId)
      const queue = pending?.queues.get(queueKey)
      while (isCurrentEntry(entry) && entry.remoteDescriptionReady && queue?.length) {
        const candidate = queue.shift()
        pending.total -= 1
        try {
          await entry.pc.addIceCandidate(candidate)
        } catch (err) {
          console.warn('[webrtc] failed to add ICE candidate', err)
          onStateChange?.('ice:error', entry.peerId)
        }
      }
      if (pendingIceCandidates.get(entry.peerId) === pending) {
        if (queue?.length === 0) pending?.queues.delete(queueKey)
        if (pending?.queues.size === 0) pendingIceCandidates.delete(entry.peerId)
      }
    })().finally(() => {
      entry.iceDrain = null
    })
    return entry.iceDrain
  }

  function settleControl(entry, id, acknowledged) {
    const pending = entry.pendingControls.get(id)
    if (!pending) return false
    entry.pendingControls.delete(id)
    if (pending.timer) clearTimeout(pending.timer)
    pending.resolve(acknowledged)
    return true
  }

  function settleAllControls(entry, acknowledged = false) {
    for (const id of [...entry.pendingControls.keys()]) {
      settleControl(entry, id, acknowledged)
    }
  }

  function nextControlEpoch() {
    try {
      const epoch = createControlEpoch?.()
      if (typeof epoch === 'string' && epoch.trim().length > 0 && epoch.length <= 240) return epoch
    } catch {}
    return defaultCreateControlEpoch()
  }

  function resetControlSession(entry) {
    settleAllControls(entry)
    entry.controlEpoch = nextControlEpoch()
    entry.controlSequence = 0
    entry.handledControlIds.clear()
  }

  function sendControlAttempt(entry, pending) {
    if (!entry.pendingControls.has(pending.id)) return
    const dc = entry.controlsDc
    if (!dc || dc !== pending.channel || dc.readyState !== 'open') {
      settleControl(entry, pending.id, false)
      return
    }

    pending.attempts += 1
    try { dc.send(pending.payload) } catch {}
    if (!entry.pendingControls.has(pending.id)) return
    pending.timer = setTimeout(() => {
      pending.timer = null
      if (!entry.pendingControls.has(pending.id)) return
      if (pending.attempts >= maxControlAttempts) {
        settleControl(entry, pending.id, false)
        return
      }
      sendControlAttempt(entry, pending)
    }, ackTimeoutMs)
  }

  function handleControlMessage(entry, dc, message) {
    if (
      !isCurrentEntry(entry)
      || entry.controlsDc !== dc
      || dc.readyState !== 'open'
      || !message
      || typeof message !== 'object'
      || Array.isArray(message)
    ) return

    if (message.type === 'ping') {
      if (Number.isFinite(message.ts) && dc.readyState === 'open') {
        try { dc.send(JSON.stringify({ type: 'pong', ts: message.ts })) } catch {}
      }
      return
    }

    if (message.type === 'pong') {
      if (Number.isFinite(message.ts) && typeof onLatency === 'function') {
        const elapsed = nowMs() - message.ts
        if (elapsed >= 0 && elapsed <= 60_000) {
          const rttMs = Math.max(1, Math.round(elapsed))
          try { onLatency(rttMs, entry.peerId) } catch {}
        }
      }
      return
    }

    if (message.type === 'input-state') {
      if (Number.isInteger(message.seq) && Array.isArray(message.buttons)) {
        onInputState?.(message, entry.peerId)
      }
      return
    }

    if (message.type === 'control-ack') {
      if (validControlId(message.id)) settleControl(entry, message.id, true)
      return
    }

    if (
      message.type !== 'control-pulse'
      || !validControlId(message.id)
      || !CONTROL_BUTTONS.has(message.button)
    ) return

    if (dc.readyState === 'open') {
      try { dc.send(JSON.stringify({ type: 'control-ack', id: message.id })) } catch {}
    }
    if (!rememberBoundedId(entry.handledControlIds, message.id)) return
    onControlPulse?.(message, entry.peerId)
  }

  function wireInputChannel(entry, dc) {
    dc.onopen = () => {
      if (!isCurrentEntry(entry) || entry.inputDc !== dc) return
      onStateChange?.('dc:open', entry.peerId)
    }
    dc.onclose = () => {
      if (!isCurrentEntry(entry) || entry.inputDc !== dc) return
      entry.inputDc = null
      settleAllControls(entry)
      onStateChange?.('dc:close', entry.peerId)
    }
    dc.onmessage = (event) => {
      if (!isCurrentEntry(entry) || entry.inputDc !== dc) return
      const message = parsedMessage(event)
      if (message !== INVALID_MESSAGE) onDataMessage?.(message, entry.peerId)
    }
  }

  function wireControlsChannel(entry, dc) {
    dc.onopen = () => {
      if (!isCurrentEntry(entry) || entry.controlsDc !== dc) return
      resetControlSession(entry)
      startPingTimer(entry, dc)
      onStateChange?.('controls:open', entry.peerId)
    }
    dc.onclose = () => {
      if (!isCurrentEntry(entry) || entry.controlsDc !== dc) return
      clearPingTimer(entry)
      entry.controlsDc = null
      entry.controlEpoch = null
      entry.controlSequence = 0
      entry.handledControlIds.clear()
      settleAllControls(entry)
      onStateChange?.('controls:close', entry.peerId)
    }
    dc.onmessage = (event) => {
      if (!isCurrentEntry(entry)) return
      const message = parsedMessage(event)
      if (message !== INVALID_MESSAGE) handleControlMessage(entry, dc, message)
    }
  }

  function attachInputChannel(entry, dc) {
    if (entry.inputDc && entry.inputDc !== dc) {
      settleAllControls(entry)
      try { entry.inputDc.close() } catch {}
    }
    entry.inputDc = dc
    wireInputChannel(entry, dc)
  }

  function attachControlsChannel(entry, dc) {
    if (entry.controlsDc && entry.controlsDc !== dc) {
      clearPingTimer(entry)
      settleAllControls(entry)
      try { entry.controlsDc.close() } catch {}
    }
    entry.controlsDc = dc
    wireControlsChannel(entry, dc)
  }

  function attachIncomingChannel(entry, dc) {
    if (dc?.label === 'input') {
      attachInputChannel(entry, dc)
    } else if (dc?.label === 'controls') {
      attachControlsChannel(entry, dc)
    } else {
      try { dc?.close() } catch {}
    }
  }

  function getOrCreate(peerId, { initiatorStream = null, negotiationId = null } = {}) {
    let entry = peers.get(peerId)
    if (entry) return entry

    const pc = new RTCPeerConnection({ iceServers })
    entry = {
      peerId,
      negotiationId,
      isInitiator: Boolean(initiatorStream),
      iceRestartAttempted: false,
      iceRestartSeq: 0,
      pendingRestartNegotiationId: null,
      pc,
      inputDc: null,
      controlsDc: null,
      controlEpoch: null,
      controlSequence: 0,
      pendingControls: new Map(),
      handledControlIds: new Set(),
      remoteDescriptionReady: false,
      iceDrain: null,
      answerTimer: null,
      disconnectTimer: null,
      pingTimer: null,
      remoteStream: null,
      closed: false,
    }
    peers.set(peerId, entry)

    pc.onicecandidate = (ev) => {
      if (isCurrentEntry(entry) && ev.candidate) {
        signal.sendIce(peerId, ev.candidate, entry.negotiationId)
      }
    }
    pc.ontrack = (ev) => {
      if (!isCurrentEntry(entry)) return
      if (ev.receiver) {
        try {
          if ('playoutDelayHint' in ev.receiver) ev.receiver.playoutDelayHint = 0.05
        } catch {}
        try {
          if ('jitterBufferTarget' in ev.receiver) ev.receiver.jitterBufferTarget = 50
        } catch {}
      }
      let stream = ev.streams?.[0] || entry.remoteStream
      if (!stream && typeof MediaStream === 'function') {
        stream = new MediaStream()
      }
      if (
        stream &&
        ev.track &&
        typeof stream.getTracks === 'function' &&
        typeof stream.addTrack === 'function'
      ) {
        const hasTrack = stream
          .getTracks()
          .some((t) => t === ev.track || (t?.id && t.id === ev.track.id))
        if (!hasTrack) {
          try { stream.addTrack(ev.track) } catch {}
        }
      }
      if (!stream) return
      const isNewStream = entry.remoteStream !== stream
      entry.remoteStream = stream
      if (isNewStream) {
        onRemoteStream?.(stream, entry.peerId)
      }
    }
    pc.onconnectionstatechange = () => {
      if (!isCurrentEntry(entry)) return
      const state = pc.connectionState
      if (
        state === 'disconnected'
        || state === 'closed'
        || state === 'failed'
      ) {
        settleAllControls(entry)
      }
      onStateChange?.(state, entry.peerId)
      if (state === 'failed') failPeer(entry, 'connection-failed')
      else if (state === 'disconnected') armDisconnectTimeout(entry, 'connection-disconnected')
      else if (state === 'connected') {
        entry.iceRestartAttempted = false
        entry.pendingRestartNegotiationId = null
        clearDisconnectTimer(entry)
      }
    }
    pc.oniceconnectionstatechange = () => {
      if (!isCurrentEntry(entry)) return
      const state = pc.iceConnectionState
      if (
        state === 'disconnected'
        || state === 'closed'
        || state === 'failed'
      ) {
        settleAllControls(entry)
      }
      onStateChange?.('ice:' + state, entry.peerId)
      if (state === 'failed') failPeer(entry, 'ice-failed')
      else if (state === 'disconnected') armDisconnectTimeout(entry, 'ice-disconnected')
      else if (state === 'connected' || state === 'completed') {
        entry.iceRestartAttempted = false
        entry.pendingRestartNegotiationId = null
        clearDisconnectTimer(entry)
      }
    }
    pc.ondatachannel = (ev) => {
      // Guest (non-initiator) receives the host's labeled channels here.
      if (isCurrentEntry(entry)) attachIncomingChannel(entry, ev.channel)
      else {
        try { ev.channel?.close() } catch {}
      }
    }

    if (initiatorStream) {
      for (const track of initiatorStream.getTracks()) {
        if (track?.kind === 'video') {
          try {
            if (!track.contentHint) track.contentHint = 'motion'
          } catch {}
        }
        const sender = pc.addTrack(track, initiatorStream)
        if (track?.kind === 'video') {
          applySenderEncoding(sender, currentViewerCount)
        }
      }
      attachInputChannel(
        entry,
        pc.createDataChannel('input', { ordered: false, maxRetransmits: 0 }),
      )
      attachControlsChannel(
        entry,
        pc.createDataChannel('controls', { ordered: true }),
      )
    }

    return entry
  }

  async function startCall(peerId, stream) {
    // Every retry gets a fresh PC and a new token. This makes delayed answer
    // and ICE frames from the previous attempt harmless.
    closePeer(peerId)
    const negotiationId = createNegotiationId()
    const entry = getOrCreate(peerId, { initiatorStream: stream, negotiationId })
    const { pc } = entry
    let offer
    try {
      offer = await pc.createOffer()
      if (!isCurrentEntry(entry)) return false
      await pc.setLocalDescription(offer)
    } catch {
      if (isCurrentEntry(entry)) failPeer(entry, 'offer-error')
      return false
    }
    if (!isCurrentEntry(entry)) return false
    if (signal.sendOffer(peerId, offer, negotiationId) === false) {
      closePeer(peerId)
      return false
    }
    armAnswerTimeout(entry)
    return true
  }

  async function handleOffer(fromPeerId, sdp, rawNegotiationId = null) {
    const negotiationId = normalizeNegotiationId(rawNegotiationId)
    const existing = peers.get(fromPeerId)
    let entry = null
    let isInPlaceRestart = false
    if (existing) {
      if (
        negotiationId
        && existing.negotiationId
        && negotiationId.startsWith(`${existing.negotiationId}#r`)
      ) {
        entry = existing
        isInPlaceRestart = true
      } else {
        if (!negotiationId && existing.negotiationId) return false
        if (negotiationId && existing.negotiationId) {
          const comparison = compareNegotiationIds(negotiationId, existing.negotiationId)
          if (comparison !== null && comparison <= 0) return false
        }
        closePeer(fromPeerId)
      }
    }
    if (!entry) {
      entry = getOrCreate(fromPeerId, { negotiationId })
    }
    const { pc } = entry
    if (!isInPlaceRestart) entry.remoteDescriptionReady = false
    try {
      await pc.setRemoteDescription(new RTCSessionDescription(sdp))
    } catch (err) {
      if (isCurrentEntry(entry)) failPeer(entry, 'offer-error')
      return false
    }
    if (!isCurrentEntry(entry)) return
    entry.remoteDescriptionReady = true
    await drainIceCandidates(entry)
    if (!isCurrentEntry(entry)) return
    let answer
    try {
      answer = await pc.createAnswer()
      if (!isCurrentEntry(entry)) return
      await pc.setLocalDescription(answer)
    } catch {
      if (isCurrentEntry(entry)) failPeer(entry, 'answer-error')
      return false
    }
    if (!isCurrentEntry(entry)) return
    signal.sendAnswer(fromPeerId, answer, isInPlaceRestart ? negotiationId : entry.negotiationId)
    return true
  }

  async function handleAnswer(fromPeerId, sdp, rawNegotiationId = null) {
    const entry = peers.get(fromPeerId)
    if (!entry) return
    const negotiationId = normalizeNegotiationId(rawNegotiationId)
    const matchesPrimary = entry.negotiationId === negotiationId
    const matchesRestart = Boolean(
      entry.pendingRestartNegotiationId && entry.pendingRestartNegotiationId === negotiationId,
    )
    if (!matchesPrimary && !matchesRestart) return false
    if (matchesRestart) entry.pendingRestartNegotiationId = null
    if (!matchesRestart) entry.remoteDescriptionReady = false
    try {
      await entry.pc.setRemoteDescription(new RTCSessionDescription(sdp))
    } catch (err) {
      if (isCurrentEntry(entry)) failPeer(entry, 'answer-error')
      return false
    }
    if (!isCurrentEntry(entry)) return
    entry.remoteDescriptionReady = true
    clearAnswerTimer(entry)
    await drainIceCandidates(entry)
    return true
  }

  async function handleIce(fromPeerId, candidate, rawNegotiationId = null) {
    const negotiationId = normalizeNegotiationId(rawNegotiationId)
    const entry = peers.get(fromPeerId)
    if (entry && entry.negotiationId !== negotiationId) return false
    enqueueIceCandidate(fromPeerId, candidate, negotiationId)
    if (!entry || !isCurrentEntry(entry) || !entry.remoteDescriptionReady) return
    await drainIceCandidates(entry)
    return true
  }

  function sendData(msg) {
    const data = JSON.stringify(msg)
    for (const { inputDc } of peers.values()) {
      if (inputDc && inputDc.readyState === 'open') {
        try { inputDc.send(data) } catch {}
      }
    }
  }

  // Send a complete button-state snapshot with a monotonic sequence number.
  // Fast unreliable delivery goes on `input`; reliable ordered sync goes on
  // `controls` so a dropped release packet can never leave a button stuck.
  function sendInputState(buttons, { reliable = true, unreliable = true } = {}) {
    inputStateSeq += 1
    const payload = JSON.stringify({
      type: 'input-state',
      seq: inputStateSeq,
      buttons: Array.isArray(buttons) ? buttons : [],
    })
    let sent = false
    for (const { inputDc, controlsDc } of peers.values()) {
      if (unreliable && inputDc && inputDc.readyState === 'open') {
        try { inputDc.send(payload); sent = true } catch {}
      }
      if (reliable && controlsDc && controlsDc.readyState === 'open') {
        try { controlsDc.send(payload); sent = true } catch {}
      }
    }
    return sent
  }

  function sendControlPulse(button) {
    if (!CONTROL_BUTTONS.has(button)) return Promise.resolve(false)
    const entry = [...peers.values()].find(({ controlsDc, controlEpoch }) => (
      controlsDc?.readyState === 'open' && controlEpoch
    ))
    if (!entry) return Promise.resolve(false)

    entry.controlSequence += 1
    const id = `${entry.controlEpoch}:${entry.controlSequence}`
    const message = { type: 'control-pulse', id, button }
    const payload = JSON.stringify(message)

    return new Promise((resolve) => {
      const pending = {
        id,
        channel: entry.controlsDc,
        payload,
        attempts: 0,
        timer: null,
        resolve,
      }
      entry.pendingControls.set(id, pending)
      sendControlAttempt(entry, pending)
    })
  }

  function closeEntry(entry) {
    entry.closed = true
    entry.remoteDescriptionReady = false
    clearAnswerTimer(entry)
    clearDisconnectTimer(entry)
    clearPingTimer(entry)
    settleAllControls(entry)
    try { entry.inputDc?.close() } catch {}
    try { entry.controlsDc?.close() } catch {}
    try { entry.pc.close() } catch {}
    entry.inputDc = null
    entry.controlsDc = null
    entry.remoteStream = null
    entry.controlEpoch = null
    entry.controlSequence = 0
    entry.handledControlIds.clear()
  }

  function close() {
    for (const entry of peers.values()) closeEntry(entry)
    peers.clear()
    pendingIceCandidates.clear()
  }

  function closePeer(peerId) {
    clearPeerIceCandidates(peerId)
    const entry = peers.get(peerId)
    if (!entry) return
    closeEntry(entry)
    peers.delete(peerId)
  }

  return {
    setIceServers,
    updateViewerCount,
    startCall,
    handleOffer,
    handleAnswer,
    handleIce,
    sendData,
    sendInputState,
    sendControlPulse,
    closePeer,
    close,
  }
}
