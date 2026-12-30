<template>
  <Transition name="hint-fade">
    <div
      v-if="open"
      class="keymap-hint"
      :class="{ 'force-visible': forceVisible }"
      role="region"
      aria-label="键位速查"
      data-testid="keymap-hint-overlay"
    >
      <div class="kh-items">
        <span class="kh-chip">
          <strong>方向</strong>
          <kbd>{{ dpadSummary }}</kbd>
        </span>
        <span v-for="item in faceAndSystemItems" :key="item.key" class="kh-chip">
          <strong>{{ item.label }}</strong>
          <kbd>{{ item.bound }}</kbd>
        </span>
        <template v-if="canSave || showFastForwardHint">
          <span class="kh-sep" aria-hidden="true">·</span>
          <template v-if="canSave">
            <span class="kh-chip kh-hotkey"><kbd>F5</kbd>快存</span>
            <span class="kh-chip kh-hotkey"><kbd>F8</kbd>快读</span>
            <span class="kh-chip kh-hotkey"><kbd>F2</kbd>存档</span>
          </template>
          <span v-if="showFastForwardHint" class="kh-chip kh-hotkey"><kbd>Tab</kbd>快进</span>
        </template>
      </div>
      <button
        type="button"
        class="kh-close"
        data-testid="dismiss-keymap-hint"
        aria-label="关闭键位提示"
        @click="$emit('close')"
      >
        ×
      </button>
    </div>
  </Transition>
</template>

<script setup>
import { computed } from 'vue'
import { getPlatform } from '../../constants/platforms.js'
import { BUTTON_DEFS, keyboardKeyLabel } from '../../composables/useInputMapping.js'

const props = defineProps({
  open: { type: Boolean, default: false },
  forceVisible: { type: Boolean, default: false },
  platform: { type: String, default: 'arcade' },
  keyboardMapping: { type: Object, default: () => ({}) },
  canSave: { type: Boolean, default: true },
  showFastForwardHint: { type: Boolean, default: true },
})

defineEmits(['close'])

function displayKey(raw) {
  const label = keyboardKeyLabel(raw || '')
  return label ? String(label).toUpperCase() : '—'
}

const dpadSummary = computed(() => {
  const kb = props.keyboardMapping || {}
  return [kb.up, kb.left, kb.down, kb.right].map(displayKey).join('/')
})

const faceAndSystemItems = computed(() => {
  const p = getPlatform(props.platform)
  const allowed = new Set(p?.buttons || BUTTON_DEFS.map((b) => b.key))
  const labels = p?.buttonLabels || {}
  const kb = props.keyboardMapping || {}

  const candidates = BUTTON_DEFS.filter((b) => {
    if (!allowed.has(b.key) || b.group === 'dpad') return false
    if (b.group === 'shoulder') return Boolean(labels[b.key])
    return true
  }).map((b) => ({
    key: b.key,
    group: b.group === 'system' ? 'system' : 'action',
    label: labels[b.key] || (props.platform === 'arcade' && b.key === 'select' ? '投币' : b.label),
    bound: displayKey(kb[b.key]),
  }))

  return candidates.sort((a, b) => {
    if (a.group !== b.group) return a.group === 'action' ? -1 : 1
    if (a.group === 'system') return 0
    return String(a.label).localeCompare(String(b.label), undefined, { numeric: true })
  })
})
</script>

<style scoped>
.keymap-hint {
  position: absolute;
  bottom: 18px;
  left: 50%;
  transform: translateX(-50%);
  max-width: calc(100% - 28px);
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 7px 10px 7px 14px;
  border-radius: 16px;
  background: rgba(16, 16, 20, 0.9);
  backdrop-filter: blur(14px);
  -webkit-backdrop-filter: blur(14px);
  border: 1px solid rgba(255, 255, 255, 0.16);
  color: #f5f5f7;
  font-size: 12px;
  z-index: 35;
  box-shadow: 0 12px 32px rgba(0, 0, 0, 0.45);
  box-sizing: border-box;
}
.kh-items {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: center;
  gap: 6px 8px;
}
@media (min-width: 960px) {
  .keymap-hint {
    border-radius: 999px;
  }
  .kh-items {
    flex-wrap: nowrap;
  }
}
.kh-chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  white-space: nowrap;
}
.kh-chip strong {
  font-weight: 500;
  color: rgba(255, 255, 255, 0.8);
}
.kh-hotkey {
  color: rgba(255, 255, 255, 0.84);
}
.kh-sep {
  color: rgba(255, 255, 255, 0.45);
}
kbd {
  font-family: ui-monospace, monospace;
  font-size: 11px;
  font-weight: 600;
  padding: 1px 6px;
  border-radius: 5px;
  background: rgba(255, 255, 255, 0.16);
  color: #fff;
}
.kh-close {
  min-width: 28px;
  min-height: 28px;
  border-radius: 50%;
  border: 0;
  background: rgba(255, 255, 255, 0.12);
  color: #f5f5f7;
  cursor: pointer;
  font-size: 16px;
  line-height: 1;
  flex-shrink: 0;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}
.kh-close:hover {
  background: rgba(255, 255, 255, 0.24);
  color: #fff;
}
.hint-fade-enter-active,
.hint-fade-leave-active {
  transition: opacity 0.25s ease, transform 0.25s ease;
}
.hint-fade-enter-from,
.hint-fade-leave-to {
  opacity: 0;
  transform: translate(-50%, 8px);
}
@media (max-width: 767px) {
  .keymap-hint:not(.force-visible) {
    display: none;
  }
  .keymap-hint.force-visible {
    bottom: auto;
    top: calc(12px + env(safe-area-inset-top));
    border-radius: 14px;
    max-width: calc(100% - 16px);
  }
}
@media (pointer: coarse) and (hover: none) {
  .keymap-hint:not(.force-visible) {
    display: none;
  }
  .kh-close {
    min-width: 44px;
    min-height: 44px;
  }
}
</style>
