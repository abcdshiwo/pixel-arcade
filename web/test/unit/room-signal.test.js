import assert from 'node:assert/strict'
import { afterEach, beforeEach, test } from 'node:test'

import { useRoomSignal } from '../../src/composables/useRoomSignal.js'

class FakeWebSocket {
  static OPEN = 1
  static instances = []

  constructor(url) {
    this.url = url
    this.readyState = 0
    this.sent = []
    FakeWebSocket.instances.push(this)
  }

  send(payload) {
    this.sent.push(JSON.parse(payload))
  }

  close() {
    this.readyState = 3
    this.onclose?.()
  }
}

let originalWebSocket
let originalLocation

beforeEach(() => {
  FakeWebSocket.instances.length = 0
  originalWebSocket = globalThis.WebSocket
  originalLocation = globalThis.location
  globalThis.WebSocket = FakeWebSocket
  globalThis.location = { protocol: 'https:', host: 'arcade.example.com' }
})

afterEach(() => {
  globalThis.WebSocket = originalWebSocket
  globalThis.location = originalLocation
})

test('returns offer delivery status to the WebRTC caller', () => {
  const signal = useRoomSignal({ code: 'ROOM1' })
  assert.equal(signal.sendOffer('peer-1', { type: 'offer' }), false)

  signal.connect()
  const socket = FakeWebSocket.instances[0]
  socket.readyState = FakeWebSocket.OPEN

  assert.equal(signal.sendOffer('peer-1', { type: 'offer' }), true)
  assert.deepEqual(socket.sent, [{ type: 'offer', to: 'peer-1', sdp: { type: 'offer' } }])
  signal.close()
})

test('carries the negotiation token through offer answer and ICE frames', () => {
  const signal = useRoomSignal({ code: 'ROOM1' })
  signal.connect()
  const socket = FakeWebSocket.instances[0]
  socket.readyState = FakeWebSocket.OPEN

  signal.sendOffer('peer-1', { type: 'offer' }, '1710000000000-1')
  signal.sendAnswer('peer-1', { type: 'answer' }, '1710000000000-1')
  signal.sendIce('peer-1', { candidate: 'candidate:1' }, '1710000000000-1')

  assert.deepEqual(socket.sent, [
    { type: 'offer', to: 'peer-1', sdp: { type: 'offer' }, negotiationId: '1710000000000-1' },
    { type: 'answer', to: 'peer-1', sdp: { type: 'answer' }, negotiationId: '1710000000000-1' },
    {
      type: 'ice',
      to: 'peer-1',
      candidate: { candidate: 'candidate:1' },
      negotiationId: '1710000000000-1',
    },
  ])
  signal.close()
})

test('attaches per-tab clientId and stops reconnecting on close code 4000 (superseded) or terminal error frames', async () => {
  const signal = useRoomSignal({ code: 'SAME01' })
  signal.connect()
  assert.equal(FakeWebSocket.instances.length, 1)
  assert.match(FakeWebSocket.instances[0].url, /[?&]clientId=[^&]+/)

  const supersededEvents = []
  signal.on('superseded', (evt) => supersededEvents.push(evt))
  FakeWebSocket.instances[0].onclose?.({ code: 4000, reason: 'superseded' })
  await new Promise((resolve) => setTimeout(resolve, 40))
  assert.equal(FakeWebSocket.instances.length, 1)
  assert.equal(supersededEvents.length, 1)
  signal.close()

  const sigErr = useRoomSignal({ code: 'SAME01' })
  sigErr.connect()
  assert.equal(FakeWebSocket.instances.length, 2)
  FakeWebSocket.instances[1].onmessage?.({
    data: JSON.stringify({ type: 'error', reason: 'bad-password' }),
  })
  FakeWebSocket.instances[1].onclose?.({ code: 1000, reason: '' })
  await new Promise((resolve) => setTimeout(resolve, 40))
  assert.equal(FakeWebSocket.instances.length, 2)
  sigErr.close()
})

test('sends assign-p2, claim-p2, and release-p2 messages and wakes up on visibilitychange', () => {
  const listeners = new Map()
  const originalDocument = globalThis.document
  globalThis.document = {
    visibilityState: 'hidden',
    addEventListener(type, fn) {
      listeners.set(type, fn)
    },
    removeEventListener(type, fn) {
      if (listeners.get(type) === fn) listeners.delete(type)
    },
  }

  try {
    const signal = useRoomSignal({ code: 'SEAT99', clientId: 'tab-fixed-1' })
    signal.connect()
    const socket = FakeWebSocket.instances[0]
    assert.match(socket.url, /clientId=tab-fixed-1/)
    socket.readyState = FakeWebSocket.OPEN

    signal.assignP2('peer-bob')
    signal.assignP2(null)
    signal.claimP2()
    signal.releaseP2()
    assert.deepEqual(socket.sent, [
      { type: 'assign-p2', peerId: 'peer-bob' },
      { type: 'assign-p2', peerId: null },
      { type: 'claim-p2' },
      { type: 'release-p2' },
    ])

    // Transient close schedules 2s reconnect, but returning tab to visible reconnects immediately
    socket.onclose?.({ code: 1006, reason: '' })
    assert.equal(FakeWebSocket.instances.length, 1)
    globalThis.document.visibilityState = 'visible'
    listeners.get('visibilitychange')?.()
    assert.equal(FakeWebSocket.instances.length, 2)

    signal.close()
    assert.equal(listeners.has('visibilitychange'), false)
  } finally {
    globalThis.document = originalDocument
  }
})
