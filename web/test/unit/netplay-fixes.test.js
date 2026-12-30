import assert from 'node:assert/strict'
import { afterEach, beforeEach, test } from 'node:test'

import { attachAudioGainController, installAudioContextCapture } from '../../src/utils/audioGainBridge.js'
import { computeReconnectDelay, useRoomSignal } from '../../src/composables/useRoomSignal.js'
import { compareNegotiationIds, resolveVideoEncodingProfile, useWebRTC } from '../../src/composables/useWebRTC.js'
import {
  clearRoomTicket,
  formatRoomApiError,
  mapSignalErrorReason,
  readRoomTicket,
  writeRoomTicket,
} from '../../src/composables/usePlayerRoom.js'

// ── Helpers ──────────────────────────────────────────────────

function makeAudioCtxEnv() {
  let trackSeq = 0
  const closedContexts = []
  class FakeAudioContext {
    constructor() {
      this.destination = { id: 'real-dest' }
      this.currentTime = 0
      this.createdDestinations = 0
      this.closed = false
    }
    createGain() {
      return {
        gain: { value: 1, setValueAtTime(v) { this.value = v } },
        connect() {},
        disconnect() {},
      }
    }
    createBufferSource() { return { connect() {} } }
    createMediaStreamDestination() {
      this.createdDestinations += 1
      trackSeq += 1
      const track = {
        id: `audio-t-${trackSeq}`,
        kind: 'audio',
        readyState: 'live',
        stop() { this.readyState = 'ended' },
      }
      return {
        stream: {
          id: `stream-${trackSeq}`,
          getAudioTracks: () => [track],
          getTracks: () => [track],
        },
      }
    }
    close() {
      this.closed = true
      closedContexts.push(this)
    }
  }
  return { FakeAudioContext, closedContexts }
}

class FakeWebSocket {
  static OPEN = 1
  static instances = []

  constructor(url) {
    this.url = url
    this.readyState = 0
    this.sent = []
    this.closeCalled = false
    FakeWebSocket.instances.push(this)
  }

  send(payload) {
    this.sent.push(JSON.parse(payload))
  }

  close() {
    this.closeCalled = true
    this.readyState = 3
    // Simulate async browser close firing even after caller invokes close().
    const onclose = this.onclose
    if (onclose) queueMicrotask(() => onclose({ code: 1000, reason: '' }))
  }
}

function makeStorageMock() {
  const map = new Map()
  return {
    get length() { return map.size },
    getItem: (k) => (map.has(String(k)) ? map.get(String(k)) : null),
    setItem: (k, v) => map.set(String(k), String(v)),
    removeItem: (k) => map.delete(String(k)),
    clear: () => map.clear(),
    key: (i) => [...map.keys()][i] ?? null,
  }
}

class FakeDC {
  constructor(label, options = {}) {
    this.label = label
    this.options = options
    this.readyState = 'open'
    this.sent = []
  }
  send(raw) { this.sent.push(JSON.parse(raw)) }
  close() { this.readyState = 'closed'; this.onclose?.() }
}

class FakePC {
  static instances = []
  static offerError = null
  static answerError = null

  constructor() {
    this.channels = []
    this.senders = []
    this.connectionState = 'new'
    this.iceConnectionState = 'new'
    this.remoteDescription = null
    this.closed = false
    this.restartIceCalls = 0
    this.offerCalls = []
    this.parameterCalls = []
    FakePC.instances.push(this)
  }
  addTrack(track) {
    const pc = this
    const sender = {
      track,
      params: { encodings: [{}] },
      getParameters() { return sender.params },
      setParameters: async (next) => {
        sender.params = next
        pc.parameterCalls.push(next)
      },
    }
    this.senders.push(sender)
    return sender
  }
  getSenders() { return this.senders }
  createDataChannel(label, options) {
    const dc = new FakeDC(label, options)
    this.channels.push(dc)
    return dc
  }
  restartIce() { this.restartIceCalls += 1 }
  async createOffer(opts) {
    this.offerCalls.push(opts || null)
    if (FakePC.offerError) throw FakePC.offerError
    return { type: 'offer', sdp: `offer-${this.offerCalls.length}` }
  }
  async createAnswer() {
    if (FakePC.answerError) throw FakePC.answerError
    return { type: 'answer', sdp: 'answer-1' }
  }
  async setLocalDescription() {}
  async setRemoteDescription(desc) { this.remoteDescription = desc }
  async addIceCandidate() {}
  close() { this.closed = true; this.connectionState = 'closed' }
}

// ── Tests ────────────────────────────────────────────────────

let origWS
let origLocation
let origRTCPC
let origRTCSDP
let origSessionStorage

beforeEach(() => {
  FakeWebSocket.instances.length = 0
  FakePC.instances.length = 0
  FakePC.offerError = null
  FakePC.answerError = null
  origWS = globalThis.WebSocket
  origLocation = globalThis.location
  origRTCPC = globalThis.RTCPeerConnection
  origRTCSDP = globalThis.RTCSessionDescription
  origSessionStorage = globalThis.sessionStorage
  globalThis.WebSocket = FakeWebSocket
  globalThis.location = { protocol: 'https:', host: 'arcade.example.com' }
  globalThis.RTCPeerConnection = FakePC
  globalThis.RTCSessionDescription = class { constructor(d) { Object.assign(this, d) } }
  Object.defineProperty(globalThis, 'sessionStorage', {
    configurable: true,
    value: makeStorageMock(),
  })
})

afterEach(() => {
  globalThis.WebSocket = origWS
  globalThis.location = origLocation
  globalThis.RTCPeerConnection = origRTCPC
  globalThis.RTCSessionDescription = origRTCSDP
  if (origSessionStorage === undefined) {
    delete globalThis.sessionStorage
  } else {
    Object.defineProperty(globalThis, 'sessionStorage', {
      configurable: true,
      value: origSessionStorage,
    })
  }
})

test('audioGainBridge recreates MediaStreamDestination after cached audio track ends', () => {
  const { FakeAudioContext } = makeAudioCtxEnv()
  const ctx = new FakeAudioContext()
  const ctrl = attachAudioGainController(ctx)

  const s1 = ctrl.captureStream()
  assert.equal(s1.getAudioTracks()[0].readyState, 'live')
  assert.equal(ctrl.captureStream(), s1)

  s1.getAudioTracks()[0].stop()
  const s2 = ctrl.captureStream()
  assert.notEqual(s2, s1)
  assert.equal(s2.getAudioTracks()[0].readyState, 'live')
  assert.equal(ctx.createdDestinations, 2)
})

test('installAudioContextCapture handles overlapping boots and tracks all created contexts', () => {
  const { FakeAudioContext, closedContexts } = makeAudioCtxEnv()
  const fakeGlobal = { AudioContext: FakeAudioContext }

  const cap1 = installAudioContextCapture(fakeGlobal, { volume: 1 })
  const ctx1 = new fakeGlobal.AudioContext()
  const cap2 = installAudioContextCapture(fakeGlobal, { volume: 0.5 })
  const ctx2 = new fakeGlobal.AudioContext()
  const ctx3 = new fakeGlobal.AudioContext()

  // Restoring out-of-order keeps interceptor until last session exits, then restores genuine original.
  cap1.restoreConstructor()
  assert.notEqual(fakeGlobal.AudioContext, FakeAudioContext)
  cap2.restoreConstructor()
  assert.equal(fakeGlobal.AudioContext, FakeAudioContext)

  assert.equal(cap1.controllers.length, 1)
  assert.equal(cap2.controllers.length, 2)
  cap2.closeAll()
  assert.equal(closedContexts.includes(ctx2), true)
  assert.equal(closedContexts.includes(ctx3), true)
  assert.equal(closedContexts.includes(ctx1), false)
})

test('useRoomSignal sends ticket (never password), suppresses closed on manual close, and supports leave', async () => {
  const signal = useRoomSignal({ code: 'AB12CD', ticket: 'tkt-1', password: 'secret-never-in-url' })
  const closedEvents = []
  signal.on('closed', (e) => closedEvents.push(e))

  signal.connect()
  const ws = FakeWebSocket.instances[0]
  assert.match(ws.url, /ticket=tkt-1/)
  assert.doesNotMatch(ws.url, /secret-never-in-url/)
  assert.doesNotMatch(ws.url, /password=/)

  ws.readyState = FakeWebSocket.OPEN
  signal.sendChat('   ')
  assert.equal(ws.sent.length, 0)
  signal.sendChat('  你好  ')
  assert.deepEqual(ws.sent[0], { type: 'chat', text: '你好' })

  signal.close({ sendLeave: true })
  assert.deepEqual(ws.sent[1], { type: 'leave' })
  await new Promise((r) => setTimeout(r, 20))
  assert.equal(closedEvents.length, 0)
})

test('useRoomSignal handles terminal and retryable WS close codes per CONTRACT §6', async () => {
  for (const [code, eventName] of [
    [4001, 'ticket-invalid'],
    [4003, 'forbidden'],
    [4004, 'room-closed'],
    [4009, 'room-full'],
    [4010, 'account-disabled'],
  ]) {
    FakeWebSocket.instances.length = 0
    const signal = useRoomSignal({ code: 'TEST1', reconnectBaseMs: 5, reconnectMaxMs: 20 })
    const events = []
    signal.on(eventName, (e) => events.push(e))
    signal.connect()
    FakeWebSocket.instances[0].onclose?.({ code, reason: `r-${code}` })
    await new Promise((r) => setTimeout(r, 25))
    assert.equal(events.length, 1, `expected ${eventName} for close code ${code}`)
    assert.equal(FakeWebSocket.instances.length, 1, `close code ${code} must not auto-reconnect`)
    signal.close()
  }

  // Dedupe room-closed when JSON message precedes close 4004.
  FakeWebSocket.instances.length = 0
  const closedSig = useRoomSignal({ code: 'CLOSED1', reconnectBaseMs: 5 })
  let closedCount = 0
  closedSig.on('room-closed', () => { closedCount += 1 })
  closedSig.connect()
  FakeWebSocket.instances[0].onmessage?.({ data: JSON.stringify({ type: 'room-closed' }) })
  FakeWebSocket.instances[0].onclose?.({ code: 4004, reason: 'room-closed' })
  await new Promise((r) => setTimeout(r, 25))
  assert.equal(closedCount, 1)
  assert.equal(FakeWebSocket.instances.length, 1)
  closedSig.close()

  // Retryable close code 1011 must reconnect.
  FakeWebSocket.instances.length = 0
  const retrySig = useRoomSignal({ code: 'RETRY1', reconnectBaseMs: 10, reconnectMaxMs: 20 })
  retrySig.connect()
  FakeWebSocket.instances[0].onclose?.({ code: 1011, reason: 'internal' })
  await new Promise((r) => setTimeout(r, 40))
  assert.equal(FakeWebSocket.instances.length, 2)
  retrySig.close()
})

test('computeReconnectDelay uses exponential backoff capped at 15s with jitter', () => {
  assert.equal(computeReconnectDelay(1, { random: () => 0.5 }), 1000)
  assert.equal(computeReconnectDelay(2, { random: () => 0.5 }), 2000)
  assert.equal(computeReconnectDelay(3, { random: () => 0.5 }), 4000)
  assert.equal(computeReconnectDelay(4, { random: () => 0.5 }), 8000)
  assert.equal(computeReconnectDelay(5, { random: () => 0.5 }), 15000)
  assert.equal(computeReconnectDelay(10, { random: () => 1 }), 15000)
  const low = computeReconnectDelay(1, { random: () => 0 })
  const high = computeReconnectDelay(1, { random: () => 1 })
  assert.ok(low < 1000 && high > 1000)
})

test('useWebRTC closes PC on offer/answer errors, caps handledControlIds, and avoids clock-rollback drops', async () => {
  const failures = []
  const rtc = useWebRTC({
    signal: { sendOffer: () => true, sendAnswer: () => true, sendIce: () => true },
    onPeerFailure: (id, reason) => failures.push({ id, reason }),
  })

  FakePC.offerError = new Error('codec unsupported')
  assert.equal(await rtc.startCall('g1', { getTracks: () => [] }), false)
  assert.equal(FakePC.instances[0].closed, true)
  assert.equal(failures[0].reason, 'offer-error')
  FakePC.offerError = null

  FakePC.answerError = new Error('bad answer')
  assert.equal(await rtc.handleOffer('h1', { type: 'offer', sdp: 'v' }, 's1-1'), false)
  assert.equal(FakePC.instances[1].closed, true)
  assert.equal(failures[1].reason, 'answer-error')
  FakePC.answerError = null

  // Bounded FIFO control pulse deduplication (>256 evicts oldest ID).
  let pulses = 0
  const rtc2 = useWebRTC({
    signal: { sendOffer: () => true, sendAnswer: () => true, sendIce: () => true },
    onControlPulse: () => { pulses += 1 },
  })
  await rtc2.handleOffer('g2', { type: 'offer', sdp: 'v' }, 's2-1')
  const controls = new FakeDC('controls', { ordered: true })
  FakePC.instances[2].ondatachannel({ channel: controls })
  controls.onopen?.()
  for (let i = 1; i <= 260; i += 1) {
    controls.onmessage({ data: JSON.stringify({ type: 'control-pulse', id: `ep:${i}`, button: 'start' }) })
  }
  assert.equal(pulses, 260)
  // ID 260 is still in cache (ignored); ID 1 was evicted (accepted again).
  controls.onmessage({ data: JSON.stringify({ type: 'control-pulse', id: 'ep:260', button: 'start' }) })
  assert.equal(pulses, 260)
  controls.onmessage({ data: JSON.stringify({ type: 'control-pulse', id: 'ep:1', button: 'start' }) })
  assert.equal(pulses, 261)

  // Monotonic negotiation comparison immune to wall clock rollback.
  assert.equal(compareNegotiationIds('sabc123-2', 'sabc123-1'), 1)
  assert.equal(compareNegotiationIds('sabc123-1', 'sabc123-2'), -1)

  rtc.close()
  rtc2.close()
})

test('useWebRTC scales video encoding by viewer count and performs in-place ICE restart', async () => {
  const sentOffers = []
  const rtc = useWebRTC({
    signal: {
      sendOffer: (peerId, sdp, negId) => { sentOffers.push({ peerId, sdp, negId }); return true },
      sendAnswer: () => true,
      sendIce: () => true,
    },
    disconnectGraceMs: 5000,
  })
  const videoTrack = { kind: 'video', contentHint: '' }
  const stream = { getTracks: () => [videoTrack] }
  await rtc.startCall('guest-1', stream)
  assert.equal(videoTrack.contentHint, 'motion')
  const pc = FakePC.instances[0]
  assert.equal(pc.parameterCalls[0].encodings[0].maxBitrate, 3_000_000)
  assert.equal(pc.parameterCalls[0].encodings[0].maxFramerate, 60)

  rtc.updateViewerCount(5)
  assert.equal(pc.parameterCalls.at(-1).encodings[0].maxBitrate, 1_200_000)
  assert.equal(pc.parameterCalls.at(-1).encodings[0].maxFramerate, 30)
  assert.deepEqual(resolveVideoEncodingProfile(2).maxBitrate, 2_000_000)

  // Disconnect triggers in-place ICE restart with #r1 suffix.
  pc.connectionState = 'disconnected'
  pc.onconnectionstatechange()
  await new Promise((r) => setTimeout(r, 15))
  assert.equal(pc.restartIceCalls, 1)
  assert.equal(sentOffers.length, 2)
  assert.match(sentOffers[1].negId, /#r1$/)

  // Guest handles #r1 offer in-place without closing existing PC.
  const guestAnswers = []
  const guestRtc = useWebRTC({
    signal: {
      sendOffer: () => true,
      sendAnswer: (to, sdp, negId) => { guestAnswers.push({ to, sdp, negId }); return true },
      sendIce: () => true,
    },
  })
  await guestRtc.handleOffer('host', { type: 'offer', sdp: 'o1' }, sentOffers[0].negId)
  const guestPc = FakePC.instances[1]
  await guestRtc.handleOffer('host', { type: 'offer', sdp: 'o2' }, sentOffers[1].negId)
  assert.equal(guestPc.closed, false)
  assert.equal(guestAnswers[1].negId, sentOffers[1].negId)

  // Reliable input-state snapshot travels on both input and controls channels.
  const receivedStates = []
  const hostRtc2 = useWebRTC({
    signal: { sendOffer: () => true, sendAnswer: () => true, sendIce: () => true },
    onInputState: (msg, peerId) => receivedStates.push({ msg, peerId }),
  })
  await hostRtc2.startCall('guest-2', { getTracks: () => [] })
  const [inDc, ctrlDc] = FakePC.instances[2].channels
  rtc.sendInputState(['right', 'a'])
  assert.equal(pc.channels[0].sent.at(-1).type, 'input-state')
  assert.deepEqual(pc.channels[0].sent.at(-1).buttons, ['right', 'a'])
  assert.equal(pc.channels[1].sent.at(-1).type, 'input-state')
  ctrlDc.onopen?.()
  ctrlDc.onmessage({ data: JSON.stringify({ type: 'input-state', seq: 3, buttons: ['a'] }) })
  assert.deepEqual(receivedStates[0], { msg: { type: 'input-state', seq: 3, buttons: ['a'] }, peerId: 'guest-2' })
  assert.ok(inDc)

  rtc.close()
  guestRtc.close()
  hostRtc2.close()
})

test('room ticket helpers and error mappers behave consistently', () => {
  assert.equal(writeRoomTicket('ab12cd', '  tok-xyz  '), true)
  assert.equal(readRoomTicket('AB12CD'), 'tok-xyz')
  globalThis.sessionStorage.setItem('room:JSON12:ticket', JSON.stringify({ ticket: 'wrapped-tok' }))
  assert.equal(readRoomTicket('json12'), 'wrapped-tok')
  clearRoomTicket('ab12cd')
  assert.equal(readRoomTicket('AB12CD'), '')

  assert.match(formatRoomApiError({ code: 'guest_play_disabled' }), /游客/)
  assert.match(formatRoomApiError({ code: 'bad_room_password' }), /密码/)
  assert.match(formatRoomApiError({ code: 'room_closed' }), /结束/)
  assert.match(mapSignalErrorReason('password-changed'), /密码已变更/)
  assert.match(mapSignalErrorReason('room-full'), /已满/)
})
