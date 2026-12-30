<template>
  <div class="portal crt-screen" ref="wrapperRef" @click="focusCanvas">
    <!-- Nostalgist's generated <canvas> is appended here on boot -->
  </div>
</template>

<script setup>
import { onBeforeUnmount, onMounted, watch } from 'vue'
import { useEmulator } from '../../composables/useEmulator.js'
import { runtimeRomKey } from '../../composables/nostalgist.js'

const props = defineProps({
  core: { type: String, required: true },
  coreJsUrl: { type: String, default: '' },
  coreWasmUrl: { type: String, default: '' },
  // Either a single { fileName, fileContent } or an array of them — arcade
  // clones need their parent romset mounted alongside the clone in the VFS.
  rom: { type: [Object, Array], required: true },
  bios: { type: Array, default: () => [] },
  sram: { type: [Object, Uint8Array], default: null },
  volume: { type: Number, default: 1 },
  muted: { type: Boolean, default: false },
  retroarchConfig: { type: Object, default: () => ({}) },
})
const emit = defineEmits(['booted', 'error', 'progress'])

const {
  wrapperRef,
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
} = useEmulator()

let switchSeq = 0
let unmounted = false
let bootAbort = null

function focusCanvas() {
  try { canvas()?.focus?.({ preventScroll: true }) } catch {}
}

async function start(seq = switchSeq) {
  try { bootAbort?.abort() } catch {}
  const controller = typeof AbortController === 'function' ? new AbortController() : null
  bootAbort = controller

  try {
    const result = await boot({
      core: props.core,
      coreJsUrl: props.coreJsUrl,
      coreWasmUrl: props.coreWasmUrl,
      rom: props.rom,
      bios: props.bios,
      sram: props.sram,
      volume: props.volume,
      muted: props.muted,
      retroarchConfig: props.retroarchConfig,
      signal: controller?.signal,
      onProgress: (info) => {
        if (!unmounted && seq === switchSeq) emit('progress', info)
      },
    })
    if (unmounted || seq !== switchSeq || result === null) return
    emit('booted')
  } catch (err) {
    if (unmounted || seq !== switchSeq || err?.aborted) return
    console.error('[emulator] boot failed', err)
    emit('error', err)
  } finally {
    if (bootAbort === controller) bootAbort = null
  }
}

onMounted(() => {
  const seq = ++switchSeq
  start(seq)
})

onBeforeUnmount(() => {
  unmounted = true
  switchSeq += 1
  try { bootAbort?.abort() } catch {}
  bootAbort = null
})

watch(() => props.volume, (v) => setVolume?.(v))
watch(() => props.muted, (m) => setMuted?.(m))

watch(() => [runtimeRomKey(props.rom), props.core, props.coreJsUrl, props.coreWasmUrl], async ([newKey, newCore, newJs, newWasm], [oldKey, oldCore, oldJs, oldWasm]) => {
  if (newKey === oldKey && newCore === oldCore && newJs === oldJs && newWasm === oldWasm) return
  const seq = ++switchSeq
  try { bootAbort?.abort() } catch {}
  await destroy()
  if (unmounted || seq !== switchSeq) return
  await start(seq)
})

defineExpose({
  isPaused,
  isFastForward,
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
  toggleFullscreen,
  captureAudioStream,
  get canvas() { return canvas() },
})
</script>

<style scoped>
.portal {
  width: 100%;
  height: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
  background: #000;
  position: relative;
}
/* Nostalgist's canvas is inserted via JS so the rule has to escape :deep() */
.portal :deep(.portal-canvas) {
  display: block;
  width: 100% !important;
  height: 100% !important;
  max-width: 100% !important;
  max-height: 100% !important;
  object-fit: contain !important;
  position: static !important;
  inset: auto !important;
  top: auto !important;
  right: auto !important;
  bottom: auto !important;
  left: auto !important;
  z-index: auto !important;
  image-rendering: pixelated;
  image-rendering: crisp-edges;
  background: #000;
  outline: none;
}
@media (max-width: 768px) and (orientation: portrait) {
  .portal {
    align-items: flex-start;
  }
  .portal :deep(.portal-canvas) {
    object-position: top center !important;
  }
}
</style>
