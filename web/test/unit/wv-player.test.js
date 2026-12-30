import assert from 'node:assert/strict'
import test from 'node:test'

import { cachedFetch } from '../../src/composables/useBlobCache.js'
import { useEmulator } from '../../src/composables/useEmulator.js'
import { normalizeKeyboardKey, RESERVED_HOTKEY_TOKENS } from '../../src/composables/useInputMapping.js'
import { resolvePlayerHotkey } from '../../src/utils/playerHotkeys.js'
import { formatPlayerError } from '../../src/composables/usePlayerLoading.js'

function fakeCanvas() {
  const classes = new Set()
  return {
    style: {},
    isConnected: true,
    classList: {
      add: (c) => classes.add(c),
      contains: (c) => classes.has(c),
    },
    setAttribute() {},
    focus() {},
    remove() { this.isConnected = false },
  }
}

test('cachedFetch degrades gracefully when indexedDB.open fails and surfaces structured JSON errors', async () => {
  const origIDB = globalThis.indexedDB
  const origFetch = globalThis.fetch
  try {
    Object.defineProperty(globalThis, 'indexedDB', {
      configurable: true,
      get() {
        throw new Error('SecurityError: IndexedDB disabled')
      },
    })
    globalThis.fetch = async () => new Response(
      JSON.stringify({ error: '请先登录', code: 'guest_play_disabled' }),
      { status: 401, headers: { 'content-type': 'application/json' } },
    )

    await assert.rejects(
      cachedFetch('/api/rom-builds/1/file/demo.nes'),
      (err) => {
        assert.equal(err.status, 401)
        assert.equal(err.code, 'guest_play_disabled')
        assert.equal(err.message, '请先登录')
        assert.doesNotMatch(err.message, /fetch /i)
        return true
      },
    )

    // Subsequent fetch also works without poisoned rejected dbPromise
    globalThis.fetch = async () => new Response(
      new Uint8Array([1, 2, 3, 4]),
      {
        status: 200,
        headers: {
          'content-type': 'application/octet-stream',
          'content-length': '4',
        },
      },
    )
    const progressEvents = []
    const blob = await cachedFetch('/api/rom-builds/2/file/ok.nes', {
      onProgress: (info) => progressEvents.push(info),
    })
    assert.equal(blob.size, 4)
    assert.ok(progressEvents.length > 0)
    assert.equal(progressEvents.at(-1).percent, 100)
  } finally {
    Object.defineProperty(globalThis, 'indexedDB', {
      configurable: true,
      writable: true,
      value: origIDB,
    })
    globalThis.fetch = origFetch
  }
})

test('useEmulator closes AudioContext even when emu.start() throws after creating one', async () => {
  let closed = 0
  class FakeAudioContext {
    constructor() {
      this.currentTime = 0
      this.destination = { connect() {} }
    }
    createGain() {
      return { gain: { value: 1, setValueAtTime() {} }, connect() {}, disconnect() {} }
    }
    createBufferSource() {
      return { connect() {}, disconnect() {} }
    }
    close() { closed += 1 }
  }
  const origAC = globalThis.AudioContext
  globalThis.AudioContext = FakeAudioContext
  try {
    const canvas = fakeCanvas()
    const emu = useEmulator({
      documentRef: { createElement: () => fakeCanvas() },
      navigatorRef: {},
      prepare: async () => ({
        getCanvas: () => canvas,
        async start() {
          new globalThis.AudioContext()
          throw new Error('core crashed during start')
        },
        async exit() {},
      }),
      registerBeforeUnmount: () => {},
    })
    emu.wrapperRef.value = { append() {} }
    await assert.rejects(
      emu.boot({ core: 'fceumm', rom: { fileName: 'a.nes', fileContent: new Uint8Array([1]) } }),
      /core crashed/,
    )
    assert.equal(closed, 1)
    assert.equal(globalThis.AudioContext, FakeAudioContext)
  } finally {
    globalThis.AudioContext = origAC
  }
})

test('useEmulator serializes overlapping boot() calls so global AudioContext is never hijacked', async () => {
  class OrigAudioContext {
    constructor() {
      this.currentTime = 0
      this.destination = { connect() {} }
    }
    createGain() {
      return { gain: { value: 1, setValueAtTime() {} }, connect() {}, disconnect() {} }
    }
    close() {}
  }
  const origAC = globalThis.AudioContext
  globalThis.AudioContext = OrigAudioContext

  let releaseFirst
  const firstEntered = new Promise((res) => { releaseFirst = res })
  let gateResolve
  const firstGate = new Promise((res) => { gateResolve = res })

  const makeControls = (startFn) => {
    const canvas = fakeCanvas()
    const ctrl = useEmulator({
      documentRef: { createElement: () => fakeCanvas() },
      navigatorRef: {},
      prepare: async () => ({
        getCanvas: () => canvas,
        start: startFn,
        async exit() {},
      }),
      registerBeforeUnmount: () => {},
    })
    ctrl.wrapperRef.value = { append() {} }
    return ctrl
  }

  try {
    const c1 = makeControls(async () => {
      releaseFirst()
      await firstGate
    })
    const c2 = makeControls(async () => {})

    const p1 = c1.boot({ core: 'fceumm', rom: 'a.nes' })
    await firstEntered
    const p2 = c2.boot({ core: 'fceumm', rom: 'b.nes' })
    gateResolve()
    await Promise.all([p1, p2])

    assert.equal(globalThis.AudioContext, OrigAudioContext)
    await c1.destroy()
    await c2.destroy()
  } finally {
    globalThis.AudioContext = origAC
  }
})

test('useEmulator removes multiple DOM listeners of the same type registered by Nostalgist', async () => {
  const removed = []
  const origAdd = EventTarget.prototype.addEventListener
  const origDocAdd = globalThis.document
  const fakeDoc = {
    createElement: () => fakeCanvas(),
    removeEventListener(type, listener) {
      removed.push({ target: 'doc', type, listener })
    },
  }
  const origGlobalDoc = globalThis.document
  const origGlobalAdd = globalThis.addEventListener
  const origGlobalRemove = globalThis.removeEventListener
  const addedListeners = []

  globalThis.document = fakeDoc
  EventTarget.prototype.addEventListener = function (type, listener) {
    addedListeners.push({ target: this, type, listener })
  }
  globalThis.removeEventListener = (type, listener) => {
    removed.push({ target: 'win', type, listener })
  }

  try {
    const fn1 = () => {}
    const fn2 = () => {}
    const internal = {
      recordGlobalDOMEventListeners() {},
      removeGlobalDOMEventListeners() {},
    }
    const canvas = fakeCanvas()
    const ctrl = useEmulator({
      documentRef: fakeDoc,
      navigatorRef: {},
      prepare: async () => ({
        getCanvas: () => canvas,
        getEmulator: () => internal,
        async start() {
          internal.recordGlobalDOMEventListeners()
          globalThis.addEventListener('keydown', fn1)
          globalThis.addEventListener('keydown', fn2)
        },
        async exit() {
          internal.removeGlobalDOMEventListeners()
        },
      }),
      registerBeforeUnmount: () => {},
    })
    ctrl.wrapperRef.value = { append() {} }
    await ctrl.boot({ core: 'fceumm', rom: 'a.nes' })
    await ctrl.destroy()

    assert.ok(removed.some((r) => r.listener === fn1))
    assert.ok(removed.some((r) => r.listener === fn2))
    assert.equal(Object.prototype.hasOwnProperty.call(globalThis, 'addEventListener'), false)
  } finally {
    EventTarget.prototype.addEventListener = origAdd
    globalThis.document = origGlobalDoc || origDocAdd
    if (origGlobalAdd) globalThis.addEventListener = origGlobalAdd
    else delete globalThis.addEventListener
    if (origGlobalRemove) globalThis.removeEventListener = origGlobalRemove
    else delete globalThis.removeEventListener
  }
})

test('useEmulator loadState refreshes paused frames and restart clears fast-forward', async () => {
  const calls = []
  const origRaf = globalThis.requestAnimationFrame
  globalThis.requestAnimationFrame = (cb) => {
    cb()
    return 1
  }
  try {
    const canvas = fakeCanvas()
    const ctrl = useEmulator({
      documentRef: { createElement: () => fakeCanvas() },
      navigatorRef: {},
      prepare: async () => ({
        getCanvas: () => canvas,
        async start() {},
        async exit() {},
        pause() { calls.push('pause') },
        resume() { calls.push('resume') },
        restart() { calls.push('restart') },
        sendCommand(cmd) { calls.push(`cmd:${cmd}`) },
        async loadState() { calls.push('loadState') },
      }),
      registerBeforeUnmount: () => {},
    })
    ctrl.wrapperRef.value = { append() {} }
    await ctrl.boot({ core: 'fceumm', rom: 'a.nes' })

    ctrl.pause()
    calls.length = 0
    await ctrl.loadState(new Blob(['state']))
    assert.deepEqual(calls, ['loadState', 'resume', 'pause'])
    assert.equal(ctrl.isPaused.value, true)

    ctrl.setFastForward(true)
    assert.equal(ctrl.isFastForward.value, true)
    calls.length = 0
    ctrl.restart()
    assert.equal(ctrl.isFastForward.value, false)
    assert.equal(ctrl.isPaused.value, false)
    assert.deepEqual(calls, ['cmd:FAST_FORWARD', 'restart'])

    await ctrl.destroy()
  } finally {
    globalThis.requestAnimationFrame = origRaf
  }
})

test('normalizeKeyboardKey resolves Chinese IME Process events and rejects bare Process', () => {
  assert.equal(normalizeKeyboardKey('Process', 'KeyJ'), 'j')
  assert.equal(normalizeKeyboardKey('Process', 'KeyW'), 'w')
  assert.equal(normalizeKeyboardKey('Process', ''), '')
  assert.equal(normalizeKeyboardKey('Unidentified', ''), '')
  assert.ok(RESERVED_HOTKEY_TOKENS.has('f5'))
  assert.ok(RESERVED_HOTKEY_TOKENS.has('tab'))
})

test('resolvePlayerHotkey only triggers Tab fast-forward when canvas is focused', () => {
  assert.equal(
    resolvePlayerHotkey(
      { type: 'keydown', key: 'Tab', code: 'Tab' },
      { canvasFocused: false, inputModalOpen: false },
    ),
    null,
  )
  assert.deepEqual(
    resolvePlayerHotkey(
      { type: 'keydown', key: 'Tab', code: 'Tab' },
      { canvasFocused: true, inputModalOpen: false },
    ),
    { action: 'fast-forward-on', preventDefault: true },
  )
  // Releasing Tab when focus moved out still releases fast-forward
  assert.deepEqual(
    resolvePlayerHotkey(
      { type: 'keyup', key: 'Tab', code: 'Tab' },
      { canvasFocused: false, inputModalOpen: true },
    ),
    { action: 'fast-forward-off', preventDefault: false },
  )
})

test('formatPlayerError produces friendly Chinese guidance and hides raw fetch URLs', () => {
  const authErr = formatPlayerError({ status: 401, code: 'guest_play_disabled', message: '请先登录' })
  assert.equal(authErr.needsLogin, true)
  assert.equal(authErr.canRetry, false)
  assert.equal(authErr.message, '请先登录后再游玩此游戏')

  const serverErr = formatPlayerError({ status: 500, message: 'fetch /api/rom-builds/1/file/demo.nes → 500' })
  assert.equal(serverErr.needsLogin, false)
  assert.equal(serverErr.canRetry, true)
  assert.doesNotMatch(serverErr.message, /fetch/i)
  assert.doesNotMatch(serverErr.message, /500/)
})
