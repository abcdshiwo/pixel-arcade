function clampVolume(value) {
  const num = Number(value)
  if (!Number.isFinite(num)) return 1
  return Math.min(1, Math.max(0, num))
}

function wrapSourceFactories(ctx, realDestination, busGain) {
  const factoryNames = [
    'createBufferSource',
    'createScriptProcessor',
    'createGain',
    'createMediaElementSource',
  ]

  for (const name of factoryNames) {
    const originalFactory = ctx[name]
    if (typeof originalFactory !== 'function') continue

    ctx[name] = function wrappedAudioFactory(...args) {
      const node = originalFactory.apply(this, args)
      if (node && typeof node.connect === 'function' && !node.__arcadeGainWrapped) {
        const originalConnect = node.connect
        Object.defineProperty(node, '__arcadeGainWrapped', {
          value: true,
          enumerable: false,
        })
        node.connect = function wrappedConnect(target, ...rest) {
          if (target === realDestination) {
            return originalConnect.call(this, busGain, ...rest)
          }
          return originalConnect.call(this, target, ...rest)
        }
      }
      return node
    }
  }
}

function streamHasLiveAudioTrack(stream) {
  if (!stream || typeof stream.getAudioTracks !== 'function') return Boolean(stream)
  const tracks = stream.getAudioTracks()
  if (!tracks || tracks.length === 0) return false
  return tracks.some((t) => t && t.readyState !== 'ended')
}

export function attachAudioGainController(ctx, { volume = 1, muted = false } = {}) {
  if (!ctx || typeof ctx.createGain !== 'function' || !ctx.destination) return null

  const realDestination = ctx.destination
  const busGain = ctx.createGain()
  const speakerGain = ctx.createGain()
  busGain.connect(speakerGain)
  speakerGain.connect(realDestination)

  let currentVolume = clampVolume(volume)
  let currentMuted = Boolean(muted)
  let mediaDestination = null

  function applyGain() {
    const effective = currentMuted ? 0 : currentVolume
    try {
      if (typeof speakerGain.gain?.setValueAtTime === 'function') {
        speakerGain.gain.setValueAtTime(effective, ctx.currentTime || 0)
      }
      if (speakerGain.gain && 'value' in speakerGain.gain) {
        speakerGain.gain.value = effective
      }
    } catch {}
  }

  function resetMediaDestination() {
    if (mediaDestination) {
      try { busGain.disconnect(mediaDestination) } catch {}
      mediaDestination = null
    }
  }

  applyGain()
  wrapSourceFactories(ctx, realDestination, busGain)

  return {
    context: ctx,
    setVolume(nextVolume) {
      currentVolume = clampVolume(nextVolume)
      applyGain()
    },
    setMuted(nextMuted) {
      currentMuted = Boolean(nextMuted)
      applyGain()
    },
    speakerGainValue() {
      return speakerGain.gain?.value ?? (currentMuted ? 0 : currentVolume)
    },
    captureStream() {
      if (mediaDestination?.stream && streamHasLiveAudioTrack(mediaDestination.stream)) {
        return mediaDestination.stream
      }
      resetMediaDestination()
      if (typeof ctx.createMediaStreamDestination !== 'function') return null
      try {
        mediaDestination = ctx.createMediaStreamDestination()
        busGain.connect(mediaDestination)
        return mediaDestination.stream || null
      } catch {
        mediaDestination = null
        return null
      }
    },
  }
}

// Track active capture sessions per global object so concurrent/overlapping
// boots never capture an already-intercepted constructor as the "original"
// and leave global AudioContext permanently wrapped.
const captureStacks = new WeakMap()

function getCaptureState(targetGlobal) {
  let state = captureStacks.get(targetGlobal)
  if (!state) {
    state = {
      sessions: [],
      baseAudioContext: null,
      baseWebkitAudioContext: null,
      installed: false,
      wrappedAudioContext: null,
      wrappedWebkitAudioContext: null,
    }
    captureStacks.set(targetGlobal, state)
  }
  return state
}

function dispatchCaptureToSessions(state, ctx, initialAudio) {
  const controller = attachAudioGainController(ctx, initialAudio)
  if (!controller) return
  // Attribute newly created AudioContext to the latest active capture session.
  const target = state.sessions[state.sessions.length - 1]
  if (target) target.addController(controller)
}

function ensureInterceptorsInstalled(targetGlobal, state) {
  if (state.installed) return
  state.baseAudioContext = typeof targetGlobal.AudioContext === 'function'
    ? targetGlobal.AudioContext
    : null
  state.baseWebkitAudioContext = typeof targetGlobal.webkitAudioContext === 'function'
    ? targetGlobal.webkitAudioContext
    : null

  function makeInterceptor(BaseCtor) {
    function InterceptedAudioContext(...args) {
      const ctx = new BaseCtor(...args)
      const active = state.sessions[state.sessions.length - 1]
      dispatchCaptureToSessions(state, ctx, active?.initialAudio || {})
      return ctx
    }
    InterceptedAudioContext.prototype = BaseCtor.prototype
    return InterceptedAudioContext
  }

  if (state.baseAudioContext) {
    try {
      state.wrappedAudioContext = makeInterceptor(state.baseAudioContext)
      targetGlobal.AudioContext = state.wrappedAudioContext
    } catch {}
  }
  if (state.baseWebkitAudioContext) {
    try {
      if (state.baseWebkitAudioContext === state.baseAudioContext && state.wrappedAudioContext) {
        state.wrappedWebkitAudioContext = state.wrappedAudioContext
        targetGlobal.webkitAudioContext = state.wrappedAudioContext
      } else {
        state.wrappedWebkitAudioContext = makeInterceptor(state.baseWebkitAudioContext)
        targetGlobal.webkitAudioContext = state.wrappedWebkitAudioContext
      }
    } catch {}
  }
  state.installed = true
}

function maybeRestoreOriginals(targetGlobal, state) {
  if (!state.installed || state.sessions.length > 0) return
  if (state.baseAudioContext) {
    try { targetGlobal.AudioContext = state.baseAudioContext } catch {}
  }
  if (state.baseWebkitAudioContext) {
    try { targetGlobal.webkitAudioContext = state.baseWebkitAudioContext } catch {}
  }
  state.installed = false
  state.baseAudioContext = null
  state.baseWebkitAudioContext = null
  state.wrappedAudioContext = null
  state.wrappedWebkitAudioContext = null
}

export function installAudioContextCapture(targetGlobal = globalThis, initialAudio = {}) {
  const controllers = []
  let restored = false

  if (!targetGlobal || typeof targetGlobal !== 'object') {
    return {
      get controller() { return null },
      controllers,
      closeAll() {},
      restoreConstructor() {},
    }
  }

  const state = getCaptureState(targetGlobal)
  const session = {
    initialAudio,
    addController(ctrl) {
      controllers.push(ctrl)
    },
  }
  ensureInterceptorsInstalled(targetGlobal, state)
  state.sessions.push(session)

  return {
    get controller() {
      return controllers.length > 0 ? controllers[controllers.length - 1] : null
    },
    controllers,
    closeAll() {
      for (const ctrl of controllers) {
        try { ctrl?.context?.close?.() } catch {}
      }
    },
    restoreConstructor() {
      if (restored) return
      restored = true
      const idx = state.sessions.indexOf(session)
      if (idx !== -1) state.sessions.splice(idx, 1)
      maybeRestoreOriginals(targetGlobal, state)
    },
  }
}
