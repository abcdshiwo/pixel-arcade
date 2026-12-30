<template>
  <Teleport to="body">
    <Transition name="dialog-fade">
      <div
        v-if="current"
        class="pa-dialog-mask"
        data-testid="global-dialog-mask"
        @click.self="onBackdrop"
      >
        <div
          ref="panelRef"
          class="pa-dialog-panel"
          :role="current.type === 'prompt' ? 'dialog' : 'alertdialog'"
          aria-modal="true"
          :aria-labelledby="titleId"
          :aria-describedby="current.message ? descId : undefined"
          data-testid="global-dialog"
        >
          <header class="pa-dialog-head">
            <h3 :id="titleId" class="pa-dialog-title">{{ current.title }}</h3>
            <button
              type="button"
              class="btn btn-ghost btn-icon btn-sm"
              aria-label="关闭"
              @click="onCancel"
            >
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" aria-hidden="true">
                <path d="M18 6 6 18M6 6l12 12" />
              </svg>
            </button>
          </header>

          <form class="pa-dialog-body" @submit.prevent="onConfirm">
            <p v-if="current.message" :id="descId" class="pa-dialog-msg">{{ current.message }}</p>

            <div v-if="current.type === 'prompt'" class="pa-dialog-field">
              <label :for="inputId" class="sr-only">{{ current.title }}</label>
              <input
                :id="inputId"
                ref="inputRef"
                v-model="promptValue"
                class="input"
                :type="current.inputType"
                :placeholder="current.placeholder"
                data-autofocus
                data-testid="global-dialog-input"
              />
              <p v-if="promptError" class="pa-dialog-err" role="alert">{{ promptError }}</p>
            </div>

            <footer
              class="pa-dialog-foot"
              :class="{ 'has-secondary': hasSecondaryButton }"
            >
              <button
                v-if="hasSecondaryButton"
                ref="secondaryBtnRef"
                type="button"
                class="btn pa-dialog-secondary"
                :class="current.secondaryDanger ? 'btn-danger-solid' : ''"
                :data-autofocus="defaultFocusTarget === 'secondary' ? '' : null"
                data-testid="global-dialog-secondary"
                @click="onSecondary"
              >
                {{ current.secondaryText }}
              </button>
              <button
                v-if="current.type !== 'alert'"
                ref="cancelBtnRef"
                type="button"
                class="btn"
                :data-autofocus="defaultFocusTarget === 'cancel' ? '' : null"
                data-testid="global-dialog-cancel"
                @click="onCancel"
              >
                {{ current.cancelText }}
              </button>
              <button
                ref="confirmBtnRef"
                type="submit"
                class="btn"
                :class="current.danger ? 'btn-danger-solid' : 'btn-primary'"
                :data-autofocus="defaultFocusTarget === 'confirm' ? '' : null"
                data-testid="global-dialog-confirm"
              >
                {{ current.confirmText }}
              </button>
            </footer>
          </form>
        </div>
      </div>
    </Transition>
  </Teleport>
</template>

<script setup>
import { computed, ref, watch } from 'vue'
import { activeDialog, resolveActiveDialog } from '../composables/useDialog.js'
import { useFocusTrap } from '../composables/useFocusTrap.js'

const current = activeDialog
const panelRef = ref(null)
const inputRef = ref(null)
const cancelBtnRef = ref(null)
const secondaryBtnRef = ref(null)
const confirmBtnRef = ref(null)
const promptValue = ref('')
const promptError = ref('')

const hasSecondaryButton = computed(() => (
  current.value?.type === 'confirm' && Boolean(current.value?.secondaryText)
))
const defaultFocusTarget = computed(() => {
  if (!current.value) return 'confirm'
  if (current.value.type === 'prompt') return 'input'
  if (current.value.defaultFocus === 'cancel' && current.value.type !== 'alert') return 'cancel'
  if (current.value.defaultFocus === 'secondary' && hasSecondaryButton.value) return 'secondary'
  return 'confirm'
})

const titleId = computed(() => `pa-dialog-title-${current.value?.id ?? 0}`)
const descId = computed(() => `pa-dialog-desc-${current.value?.id ?? 0}`)
const inputId = computed(() => `pa-dialog-input-${current.value?.id ?? 0}`)

watch(
  () => current.value?.id,
  () => {
    promptValue.value = current.value?.defaultValue ?? ''
    promptError.value = ''
  },
  { immediate: true },
)

function onCancel() {
  if (!current.value) return
  if (current.value.cancelValue !== undefined) resolveActiveDialog(current.value.cancelValue)
  else if (current.value.type === 'confirm') resolveActiveDialog(false)
  else if (current.value.type === 'prompt') resolveActiveDialog(null)
  else resolveActiveDialog(undefined)
}

function onSecondary() {
  if (!current.value) return
  resolveActiveDialog(current.value.secondaryValue)
}

function onBackdrop() {
  onCancel()
}

function onConfirm() {
  if (!current.value) return
  if (current.value.type === 'prompt') {
    if (current.value.validate) {
      const errMsg = current.value.validate(promptValue.value)
      if (errMsg) {
        promptError.value = errMsg
        inputRef.value?.focus?.()
        return
      }
    }
    resolveActiveDialog(promptValue.value)
    return
  }
  if (current.value.confirmValue !== undefined) resolveActiveDialog(current.value.confirmValue)
  else if (current.value.type === 'confirm') resolveActiveDialog(true)
  else resolveActiveDialog(undefined)
}

useFocusTrap(panelRef, {
  enabled: computed(() => Boolean(current.value)),
  onEscape: onCancel,
  initialFocus: () => {
    if (defaultFocusTarget.value === 'input') return inputRef.value
    if (defaultFocusTarget.value === 'cancel') return cancelBtnRef.value
    if (defaultFocusTarget.value === 'secondary') return secondaryBtnRef.value
    return confirmBtnRef.value
  },
})
</script>

<style scoped>
.pa-dialog-mask {
  position: fixed;
  inset: 0;
  background: rgba(12, 10, 9, 0.62);
  backdrop-filter: blur(6px);
  -webkit-backdrop-filter: blur(6px);
  z-index: 900;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 20px;
}

.pa-dialog-panel {
  width: 100%;
  max-width: 420px;
  padding: 22px 24px;
  background: var(--bg-1, #FFFFFF);
  color: var(--text-primary, #1C1917);
  border: 1px solid var(--border-strong, #D6D3D1);
  border-radius: var(--r-lg);
  box-shadow: var(--shadow-lg);
  opacity: 1;
}

:global(html[data-theme="dark"]) .pa-dialog-mask,
:global(body:has(.player-page)) .pa-dialog-mask {
  background: rgba(0, 0, 0, 0.78);
}

:global(body:has(.player-page)) .pa-dialog-panel {
  --bg-1: #1C1917;
  --bg-2: #292524;
  --bg-3: #44403C;
  --text-primary: #FAFAF9;
  --text-secondary: #D6D3D1;
  --text-tertiary: #A8A29E;
  --border: #292524;
  --border-strong: #44403C;
  --fill-1: rgba(250, 250, 249, 0.08);
  --fill-2: rgba(250, 250, 249, 0.14);
  --accent-btn: #0E7490;
  --error-text: #FCA5A5;
  --error-btn: #DC2626;
  background: #1C1917;
  color: #FAFAF9;
  border-color: #44403C;
}

:global(body:has(.player-page)) .pa-dialog-panel .btn:not(.btn-primary):not(.btn-danger-solid):not(.btn-ghost) {
  background: #292524;
  border-color: #44403C;
  color: #FAFAF9;
}

:global(body:has(.player-page)) .pa-dialog-panel .btn:not(.btn-primary):not(.btn-danger-solid):not(.btn-ghost):hover {
  background: #44403C;
}

.pa-dialog-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  margin-bottom: 12px;
}

.pa-dialog-title {
  margin: 0;
  font-size: 16px;
  font-weight: 600;
  color: var(--text-primary);
}

.pa-dialog-body {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.pa-dialog-msg {
  margin: 0;
  font-size: 14px;
  line-height: 1.55;
  color: var(--text-secondary);
  white-space: pre-line;
  word-break: break-word;
}

.pa-dialog-field {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.pa-dialog-err {
  margin: 0;
  font-size: 13px;
  color: var(--error-text, var(--error));
}

.pa-dialog-foot {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 4px;
}

.pa-dialog-foot.has-secondary .pa-dialog-secondary {
  margin-right: auto;
}

@media (max-width: 480px) {
  .pa-dialog-foot.has-secondary {
    flex-direction: column-reverse;
    align-items: stretch;
  }
  .pa-dialog-foot.has-secondary .btn {
    width: 100%;
    min-height: 44px;
  }
  .pa-dialog-foot.has-secondary .pa-dialog-secondary {
    margin-right: 0;
  }
}

.btn-danger-solid {
  background: var(--error-btn, #DC2626);
  border-color: var(--error-btn, #DC2626);
  color: #FFFFFF;
  font-weight: 600;
}
.btn-danger-solid:hover {
  background: #B91C1C;
  border-color: #B91C1C;
}

.dialog-fade-enter-active,
.dialog-fade-leave-active {
  transition: opacity 0.16s var(--ease-out);
}
.dialog-fade-enter-from,
.dialog-fade-leave-to {
  opacity: 0;
}
.dialog-fade-enter-active .pa-dialog-panel {
  transition: transform 0.18s var(--ease-spring);
}
.dialog-fade-enter-from .pa-dialog-panel {
  transform: scale(0.96);
}
</style>
