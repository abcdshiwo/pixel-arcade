// Vue lifecycle wrapper around Nostalgist. Uses the prepare/start two-phase
// pattern borrowed from retroassembly — we let Nostalgist own the canvas
// element (via getCanvas()) and mount it into our container once ready.

import { ref, shallowRef, onBeforeUnmount } from 'vue'
import { prepareEmulator } from './nostalgist.js'
import { installAudioContextCapture } from '../utils/audioGainBridge.js'

// Serialize the `emu.start()` global-hook window (AudioContext capture,
// getUserMedia suppression, DOM listener tracking) across overlapping boots
// so concurrent boots can never leave global AudioContext or addEventListener
// permanently patched. `destroy()` never waits on this lock.
let startCriticalSection = Promise.resolve()

function acquireStartLock() {
  let release
  const gate = new Promise((resolve) => { release = resolve })
  const prev = startCriticalSection
  startCriticalSection = prev.then(() => gate, () => gate)
  return prev.then(() => release)
}

export function createPortalCanvas(documentRef = globalThis.document) {
  const canvas = documentRef.createElement('canvas')
  canvas.setAttribute('tabindex', '-1')
  canvas.classList.add('portal-canvas')
  return canvas
}

// Nostalgist currently writes a full-screen fixed layout directly onto the
// canvas, even when the caller supplies the element. Reset those inline
// values so the player portal — and its toolbar above it — owns the layout.
export function normalizePortalCanvas(canvas) {
  Object.assign(canvas.style, {
    display: 'block',
    position: 'static',
    inset: 'auto',
    top: 'auto',
    right: 'auto',
    bottom: 'auto',
    left: 'auto',
    width: '100%',
    height: '100%',
    maxWidth: '100%',
    maxHeight: '100%',
    objectFit: 'contain',
    zIndex: 'auto',
  })
  return canvas
}

// Nostalgist's built-in `recordGlobalDOMEventListeners()` stores listeners in a
// plain object keyed by event type, overwriting earlier listeners of the same
// type so `exit()` leaks them on repeated play sessions. Patch the instance to
// record every listener in an array and remove all of them on exit.
function patchNostalgistListenerTracking(emu) {
  const internal = emu?.getEmulator?.()
  if (!internal || typeof internal.recordGlobalDOMEventListeners !== 'function') {
    return { restoreTargets: () => {}, removeAll: () => {} }
  }

  const tracked = new Map()
  const savedTargets = new Map()
  let targetsRestored = false

  const origRemove = typeof internal.removeGlobalDOMEventListeners === 'function'
    ? internal.removeGlobalDOMEventListeners.bind(internal)
    : null

  const restoreTargets = () => {
    if (targetsRestored) return
    targetsRestored = true
    for (const [eventTarget, saved] of savedTargets) {
      try {
        if (saved.hadOwn) eventTarget.addEventListener = saved.prevAdd
        else delete eventTarget.addEventListener
      } catch {}
    }
    savedTargets.clear()
  }

  const removeAll = () => {
    restoreTargets()
    for (const [eventTarget, list] of tracked) {
      for (const { type, listener, options } of list) {
        try { eventTarget.removeEventListener(type, listener, options) } catch {}
      }
      list.length = 0
    }
    tracked.clear()
    try { origRemove?.() } catch {}
  }

  internal.recordGlobalDOMEventListeners = function recordAllGlobalDOMEventListeners() {
    const targets = [globalThis, globalThis.document].filter(Boolean)
    targetsRestored = false
    for (const eventTarget of targets) {
      if (savedTargets.has(eventTarget)) continue
      const hadOwn = Object.prototype.hasOwnProperty.call(eventTarget, 'addEventListener')
      const prevAdd = hadOwn ? eventTarget.addEventListener : null
      savedTargets.set(eventTarget, { hadOwn, prevAdd })
      eventTarget.addEventListener = (...args) => {
        const [type, listener, options] = args
        let list = tracked.get(eventTarget)
        if (!list) {
          list = []
          tracked.set(eventTarget, list)
        }
        list.push({ type, listener, options })
        return EventTarget.prototype.addEventListener.apply(eventTarget, args)
      }
    }
  }

  internal.removeGlobalDOMEventListeners = removeAll
  return { restoreTargets, removeAll }
}

function releaseNostalgistReferences(emu) {
  try {
    const internal = emu?.getEmulator?.()
    if (!internal) return
    try { internal.emscripten?.JSEvents?.removeAllEventListeners?.() } catch {}
    if (internal.emscripten?.Module) {
      try { internal.emscripten.Module.canvas = null } catch {}
    }
    internal.emscripten = null
    internal.fileSystem = null
    internal.options = null
    internal.messageQueue = []
    if (internal.eventListeners) {
      internal.eventListeners.beforeLaunch = []
      internal.eventListeners.onLaunch = []
    }
  } catch {}
}

export function useEmulator({
  documentRef = globalThis.document,
  navigatorRef = globalThis.navigator,
  prepare = prepareEmulator,
  registerBeforeUnmount = onBeforeUnmount,
} = {}) {
  // Where Nostalgist's generated canvas gets inserted.
  const wrapperRef = ref(null)
  const booting = ref(false)
  const error = ref(null)
  const instance = shallowRef(null)
  const isPaused = ref(false)
  const isFastForward = ref(false)

  // Cached for WebRTC's canvas.captureStream() call later
  let currentCanvas = null
  let wakeLock = null
  let lifecycleEpoch = 0
  let activeBoots = 0
  let audioController = null
  let audioCloseAll = null
  let currentVolume = 1
  let currentMuted = false
  let lastBootOptions = null
  let currentListenerCleanup = null
  const exitedEmus = new WeakSet()

  function closeAudioController(ctrl) {
    try {
      ctrl?.context?.close?.()
    } catch {}
  }

  async function exitEmulatorOnce(emu) {
    if (!emu || exitedEmus.has(emu)) return
    exitedEmus.add(emu)
    try { await emu.exit?.() } catch {}
  }

  async function cleanupBoot(emu, canvasElement, emulatorCanvas = null, listenerCleanup = null, forceExit = true) {
    if (instance.value === emu) instance.value = null
    if (currentCanvas === emulatorCanvas || currentCanvas === canvasElement) currentCanvas = null
    if (forceExit) {
      await exitEmulatorOnce(emu)
    }
    try { listenerCleanup?.() } catch {}
    if (listenerCleanup && currentListenerCleanup === listenerCleanup) currentListenerCleanup = null
    releaseNostalgistReferences(emu)
    emulatorCanvas?.remove?.()
    if (canvasElement !== emulatorCanvas) canvasElement?.remove?.()
  }

  async function boot({
    core,
    rom,
    romUrl,
    romFileName,
    coreJsUrl,
    coreWasmUrl,
    bios = [],
    sram = null,
    state = null,
    volume,
    muted,
    retroarchConfig = {},
    shader,
    signal,
    onProgress,
  }) {
    if (!wrapperRef.value) throw new Error('wrapper not mounted')
    if (instance.value) return instance.value
    if (volume !== undefined) currentVolume = Number(volume)
    if (muted !== undefined) currentMuted = Boolean(muted)
    lastBootOptions = {
      core,
      rom,
      romUrl,
      romFileName,
      coreJsUrl,
      coreWasmUrl,
      bios,
      sram,
      retroarchConfig,
      shader,
    }
    isPaused.value = false
    isFastForward.value = false
    audioController = null
    audioCloseAll = null
    activeBoots += 1
    booting.value = true
    error.value = null
    const bootEpoch = lifecycleEpoch
    let canvasElement = null
    let emulatorCanvas = null
    let emu = null
    let localAudioController = null
    let localAudioCloseAll = null
    let listenerTracker = { restoreTargets: () => {}, removeAll: () => {} }
    try {
      // Accept either a unified `rom` (object | array | url) or the legacy
      // romUrl/romFileName pair. Normalising here keeps callers flexible.
      const romInput = rom !== undefined
        ? rom
        : (romFileName ? { fileName: romFileName, fileContent: romUrl } : romUrl)
      canvasElement = createPortalCanvas(documentRef)
      wrapperRef.value.append(canvasElement)
      emu = await prepare({
        core,
        coreJsUrl,
        coreWasmUrl,
        rom: romInput,
        bios,
        sram,
        state,
        retroarchConfig,
        shader,
        element: canvasElement,
        signal,
        onProgress,
      })

      // Re-check mount: prepareEmulator is async (seconds), the component may
      // have been torn down while we waited (e.g. guest role arrived and the
      // v-if flipped). Bail cleanly instead of crashing on a null wrapper.
      if (bootEpoch !== lifecycleEpoch || !wrapperRef.value) {
        await cleanupBoot(emu, canvasElement)
        return null
      }
      instance.value = emu

      emulatorCanvas = normalizePortalCanvas(emu.getCanvas())
      currentCanvas = emulatorCanvas
      if (!emulatorCanvas.isConnected) wrapperRef.value.append(emulatorCanvas)

      listenerTracker = patchNostalgistListenerTracking(emu)
      currentListenerCleanup = listenerTracker.removeAll

      const releaseStartLock = await acquireStartLock()
      try {
        if (bootEpoch !== lifecycleEpoch || !wrapperRef.value || instance.value !== emu) {
          await cleanupBoot(emu, canvasElement, emulatorCanvas, listenerTracker.removeAll)
          return null
        }

        const audioCapture = installAudioContextCapture(globalThis, {
          volume: currentVolume,
          muted: currentMuted,
        })
        const mediaDevices = navigatorRef?.mediaDevices
        const hadGetUserMedia = Boolean(mediaDevices && 'getUserMedia' in mediaDevices)
        const savedGetUserMedia = hadGetUserMedia ? mediaDevices.getUserMedia : undefined
        try {
          if (mediaDevices) mediaDevices.getUserMedia = null
        } catch {}

        try {
          await emu.start()
        } finally {
          listenerTracker.restoreTargets()
          localAudioController = audioCapture.controller
          localAudioCloseAll = audioCapture.closeAll
          audioController = localAudioController
          audioCloseAll = localAudioCloseAll
          audioCapture.restoreConstructor()
          try {
            if (mediaDevices && hadGetUserMedia) mediaDevices.getUserMedia = savedGetUserMedia
          } catch {}
        }
      } finally {
        releaseStartLock()
      }

      // Keep the portal layout authoritative if a core/startup hook writes
      // Nostalgist's defaults again while the emulator is starting.
      normalizePortalCanvas(emulatorCanvas)

      // destroy() invalidates the epoch before releasing the old instance. If
      // navigation/unmount happened while start() was pending, the stale boot
      // must not refocus the page or acquire a fresh wake lock afterwards.
      if (
        bootEpoch !== lifecycleEpoch
        || !wrapperRef.value
        || instance.value !== emu
      ) {
        if (localAudioCloseAll) {
          try { localAudioCloseAll() } catch {}
        } else {
          closeAudioController(localAudioController)
        }
        if (audioController === localAudioController) audioController = null
        if (audioCloseAll === localAudioCloseAll) audioCloseAll = null
        await cleanupBoot(
          emu,
          canvasElement,
          emulatorCanvas,
          listenerTracker.removeAll,
        )
        return null
      }

      emulatorCanvas.focus({ preventScroll: true })

      let acquiredWakeLock = null
      try { acquiredWakeLock = await navigatorRef?.wakeLock?.request('screen') } catch {}

      // A wake-lock request can remain pending after navigation. Never attach
      // a late lock (or report a successful boot) once destroy() invalidated
      // this lifecycle epoch.
      if (
        bootEpoch !== lifecycleEpoch
        || !wrapperRef.value
        || instance.value !== emu
      ) {
        if (localAudioCloseAll) {
          try { localAudioCloseAll() } catch {}
        } else {
          closeAudioController(localAudioController)
        }
        if (audioController === localAudioController) audioController = null
        if (audioCloseAll === localAudioCloseAll) audioCloseAll = null
        try { await acquiredWakeLock?.release?.() } catch {}
        await cleanupBoot(
          emu,
          canvasElement,
          emulatorCanvas,
          listenerTracker.removeAll,
        )
        return null
      }
      wakeLock = acquiredWakeLock

      return emu
    } catch (err) {
      if (localAudioCloseAll || audioCloseAll) {
        try { (localAudioCloseAll || audioCloseAll)() } catch {}
      } else {
        closeAudioController(localAudioController || audioController)
      }
      audioController = null
      audioCloseAll = null
      const staleBoot = bootEpoch !== lifecycleEpoch || !wrapperRef.value
        || (emu !== null && instance.value !== emu)
      await cleanupBoot(
        emu,
        canvasElement,
        emulatorCanvas,
        listenerTracker.removeAll,
        !staleBoot,
      )
      if (staleBoot) return null
      error.value = err
      throw err
    } finally {
      activeBoots = Math.max(0, activeBoots - 1)
      booting.value = activeBoots > 0
    }
  }

  async function captureCanvasPngBlob() {
    if (typeof currentCanvas?.toBlob !== 'function') return null
    const runCapture = () => new Promise((resolve) => {
      try {
        currentCanvas.toBlob((blob) => resolve(blob || null), 'image/png')
      } catch {
        resolve(null)
      }
    })
    // Run inside requestAnimationFrame so WebGL canvases with preserveDrawingBuffer=false
    // still contain the drawn frame instead of returning a transparent buffer.
    if (typeof requestAnimationFrame === 'function') {
      return new Promise((resolve) => {
        requestAnimationFrame(() => { runCapture().then(resolve) })
      })
    }
    return runCapture()
  }

  async function saveStateBundle() {
    if (!instance.value) return null
    const res = await instance.value.saveState()
    if (!res) return null
    const raThumb = res.thumbnail ?? null
    // Prefer RetroArch's software-rendered savestate thumbnail (never blank on WebGL),
    // and fall back to a rAF-timed live canvas capture when the core omits one.
    const thumbnail = (raThumb && raThumb.size > 0) ? raThumb : await captureCanvasPngBlob()
    return {
      state: res.state ?? res,
      thumbnail,
    }
  }

  async function saveState() {
    const bundle = await saveStateBundle()
    return bundle?.state ?? null
  }

  async function captureCoverBlob() {
    const inst = instance.value
    if (!inst) return null
    let rawBlob = null
    if (typeof inst.screenshot === 'function') {
      try {
        rawBlob = await inst.screenshot()
      } catch {}
    }
    if (!rawBlob && typeof currentCanvas?.toBlob === 'function') {
      rawBlob = await new Promise((resolve) => {
        try {
          currentCanvas.toBlob((blob) => resolve(blob || null), 'image/png')
        } catch {
          resolve(null)
        }
      })
    }
    if (!rawBlob && typeof inst.saveState === 'function') {
      try {
        rawBlob = (await saveStateBundle())?.thumbnail ?? null
      } catch {}
    }
    if (!rawBlob) return null

    if (
      typeof createImageBitmap === 'function' &&
      typeof documentRef?.createElement === 'function'
    ) {
      try {
        const bmp = await createImageBitmap(rawBlob)
        const maxSide = Math.max(bmp.width || 0, bmp.height || 0)
        if (maxSide > 640) {
          const scale = 640 / maxSide
          const w = Math.max(1, Math.round(bmp.width * scale))
          const h = Math.max(1, Math.round(bmp.height * scale))
          const off = documentRef.createElement('canvas')
          off.width = w
          off.height = h
          const ctx = off.getContext?.('2d')
          if (ctx && typeof off.toBlob === 'function') {
            ctx.imageSmoothingEnabled = false
            ctx.drawImage(bmp, 0, 0, w, h)
            const resized = await new Promise((resolve) =>
              off.toBlob((b) => resolve(b || null), 'image/png'),
            )
            bmp.close?.()
            if (resized) return resized
          }
        }
        bmp.close?.()
      } catch {}
    }
    return rawBlob
  }

  async function waitAnimationFrames(count = 3) {
    if (typeof requestAnimationFrame !== 'function') return
    for (let i = 0; i < count; i += 1) {
      await new Promise((resolve) => requestAnimationFrame(resolve))
    }
  }

  async function loadState(blobOrArrayBuffer) {
    if (!instance.value) return
    const inst = instance.value
    const wasPaused = isPaused.value
    await inst.loadState(blobOrArrayBuffer)
    // RetroArch applies LOAD_STATE on the next running frame; briefly unpause
    // for a few animation frames when paused so the emulator loop reliably
    // decodes and renders the loaded frame before pausing again.
    if (wasPaused && instance.value === inst && isPaused.value) {
      try {
        if (typeof inst.resume === 'function' && typeof inst.pause === 'function') {
          inst.resume()
          await waitAnimationFrames(3)
          if (instance.value === inst && isPaused.value) {
            inst.pause()
          }
        }
      } catch {}
    }
  }

  function extractSram() {
    const inst = instance.value
    if (!inst) return null
    try {
      inst.getEmscriptenModule?.()?._cmd_savefiles?.()
    } catch {}
    const sramPath = inst.getEmulator?.()?.sramFilePath
    const fs = inst.getEmscriptenFS?.()
    if (!sramPath || !fs || typeof fs.readFile !== 'function') return null
    try {
      const st = typeof fs.stat === 'function' ? fs.stat(sramPath) : null
      if (st && !(st.size > 0)) return null
      const raw = fs.readFile(sramPath, { encoding: 'binary' })
      if (!raw || !(raw.byteLength > 0)) return null
      return raw instanceof Uint8Array
        ? new Uint8Array(raw)
        : new Uint8Array(raw.buffer || raw)
    } catch {
      return null
    }
  }

  function pause() {
    if (!instance.value) return
    instance.value.pause?.()
    isPaused.value = true
  }

  function resume() {
    if (!instance.value) return
    instance.value.resume?.()
    isPaused.value = false
  }

  function togglePause() {
    if (isPaused.value) resume()
    else pause()
  }

  function restart() {
    if (!instance.value) return
    if (isFastForward.value) setFastForward(false)
    instance.value.restart?.()
    isPaused.value = false
  }

  async function pressButton(button, player = 1, durationMs = 150) {
    if (!instance.value || !button) return false
    if (typeof instance.value.press === 'function') {
      await instance.value.press({ button, player, time: durationMs })
      return true
    }
    return false
  }

  function setFastForward(enabled) {
    const next = Boolean(enabled)
    if (!instance.value || isFastForward.value === next) return
    instance.value.sendCommand?.('FAST_FORWARD')
    isFastForward.value = next
  }

  function toggleFastForward() {
    setFastForward(!isFastForward.value)
  }

  function setVolume(volume) {
    currentVolume = Number(volume)
    audioController?.setVolume?.(currentVolume)
  }

  function setMuted(muted) {
    currentMuted = Boolean(muted)
    audioController?.setMuted?.(currentMuted)
  }

  function canvas() { return currentCanvas }

  // Tap into Nostalgist's internal AudioContext via MediaStreamDestination so
  // the host-mode WebRTC path can forward audio to the guest. Prefers the
  // RWebAudio master gain bridge and falls back to legacy SDL2 / OpenAL taps.
  function captureAudioStream() {
    const bridged = audioController?.captureStream?.()
    if (bridged) return bridged

    const inst = instance.value
    if (!inst) return null
    const emuModule = inst?.getEmscripten?.()?.Module
    const ctx = emuModule?.audioContext || emuModule?.AL?.currentCtx?.audioCtx
    if (!ctx || typeof ctx.createMediaStreamDestination !== 'function') return null
    try {
      const dest = ctx.createMediaStreamDestination()
      if (emuModule?.SDL2?.audio?.scriptProcessorNode) {
        emuModule.SDL2.audio.scriptProcessorNode.connect(dest)
      } else if (emuModule?.AL?.alcDevice?.script) {
        emuModule.AL.alcDevice.script.connect(dest)
      } else {
        return null
      }
      return dest.stream
    } catch {
      return null
    }
  }

  async function toggleFullscreen() {
    const el = wrapperRef.value
    if (!el) return
    if (documentRef.fullscreenElement) {
      await documentRef.exitFullscreen?.()
    } else {
      await el.requestFullscreen?.()
    }
  }

  async function destroy({ keepBootOptions = false } = {}) {
    lifecycleEpoch += 1
    const inst = instance.value
    const ctrl = audioController
    const closeAllAudio = audioCloseAll
    const cleanupListeners = currentListenerCleanup
    const canvasEl = currentCanvas
    instance.value = null
    currentCanvas = null
    audioController = null
    audioCloseAll = null
    currentListenerCleanup = null
    if (!keepBootOptions) lastBootOptions = null
    isPaused.value = false
    isFastForward.value = false
    if (closeAllAudio) {
      try { closeAllAudio() } catch {}
    } else {
      closeAudioController(ctrl)
    }
    try { await wakeLock?.release() } catch {}
    wakeLock = null
    if (inst) {
      await exitEmulatorOnce(inst)
      releaseNostalgistReferences(inst)
    }
    try { cleanupListeners?.() } catch {}
    canvasEl?.remove?.()
  }

  async function reboot({ retroarchConfig, sram, state } = {}) {
    if (!lastBootOptions) return null
    const nextOptions = {
      ...lastBootOptions,
      ...(retroarchConfig !== undefined ? { retroarchConfig } : {}),
      ...(sram !== undefined ? { sram } : {}),
      volume: currentVolume,
      muted: currentMuted,
    }
    await destroy({ keepBootOptions: true })
    const bootedInstance = await boot(nextOptions)
    if (bootedInstance && state) {
      await loadState(state)
      await waitAnimationFrames(2)
    }
    return bootedInstance
  }

  registerBeforeUnmount(() => { destroy() })

  return {
    wrapperRef,
    booting,
    error,
    instance,
    isPaused,
    isFastForward,
    boot,
    saveState,
    saveStateBundle,
    captureCoverBlob,
    loadState,
    extractSram,
    pause,
    resume,
    togglePause,
    restart,
    pressButton,
    setFastForward,
    toggleFastForward,
    setVolume,
    setMuted,
    reboot,
    canvas,
    captureAudioStream,
    toggleFullscreen,
    destroy,
  }
}
