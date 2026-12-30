<template>
  <Teleport to="body">
    <div class="pa-toast-stack" aria-label="系统提示" data-testid="toast-stack">
      <TransitionGroup name="toast-slide">
        <div
          v-for="item in activeToasts"
          :key="item.id"
          class="pa-toast"
          :class="`pa-toast--${item.type}`"
          :role="item.type === 'error' ? 'alert' : 'status'"
          :aria-live="item.type === 'error' ? 'assertive' : 'polite'"
          :data-testid="`toast-${item.type}`"
        >
          <span class="pa-toast-dot" aria-hidden="true"></span>
          <span class="pa-toast-text">{{ item.message }}</span>
          <span v-if="item.count > 1" class="pa-toast-count">×{{ item.count }}</span>
          <button
            type="button"
            class="pa-toast-close"
            aria-label="关闭提示"
            @click="dismissToast(item.id)"
          >
            <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" aria-hidden="true">
              <path d="M18 6 6 18M6 6l12 12" />
            </svg>
          </button>
        </div>
      </TransitionGroup>
    </div>
  </Teleport>
</template>

<script setup>
import { activeToasts, dismissToast } from '../composables/useDialog.js'
</script>

<style scoped>
.pa-toast-stack {
  position: fixed;
  top: auto;
  bottom: var(--pa-toast-bottom, calc(20px + env(safe-area-inset-bottom, 0px)));
  left: 50%;
  transform: translateX(-50%);
  z-index: 950;
  display: flex;
  flex-direction: column-reverse;
  align-items: center;
  gap: 8px;
  width: min(440px, calc(100vw - 24px));
  pointer-events: none;
  transition: bottom 0.16s var(--ease-out);
}

.pa-toast {
  pointer-events: auto;
  display: flex;
  align-items: center;
  gap: 8px;
  max-width: 100%;
  padding: 10px 12px 10px 14px;
  border-radius: var(--r-md);
  background: var(--bg-1);
  color: var(--text-primary);
  border: 1px solid var(--border-strong);
  box-shadow: var(--shadow-md);
  font-size: 13px;
  line-height: 1.4;
}

.pa-toast-dot {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  flex-shrink: 0;
  background: var(--accent);
}

.pa-toast--success {
  border-color: color-mix(in srgb, var(--success) 45%, var(--border-strong));
}
.pa-toast--success .pa-toast-dot {
  background: var(--success);
}

.pa-toast--error {
  border-color: color-mix(in srgb, var(--error) 50%, var(--border-strong));
}
.pa-toast--error .pa-toast-dot {
  background: var(--error);
}

.pa-toast-text {
  min-width: 0;
  word-break: break-word;
}

.pa-toast-count {
  flex-shrink: 0;
  font-size: 11px;
  color: var(--text-tertiary);
  font-variant-numeric: tabular-nums;
}

.pa-toast-close {
  flex-shrink: 0;
  width: 24px;
  height: 24px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 0;
  border: 0;
  border-radius: var(--r-xs);
  background: transparent;
  color: var(--text-tertiary);
  cursor: pointer;
}
.pa-toast-close:hover {
  background: var(--bg-2);
  color: var(--text-primary);
}

.toast-slide-enter-active,
.toast-slide-leave-active {
  transition: opacity 0.16s var(--ease-out), transform 0.16s var(--ease-out);
}
.toast-slide-enter-from,
.toast-slide-leave-to {
  opacity: 0;
  transform: translateY(8px);
}
</style>
