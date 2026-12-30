<template>
  <Teleport to="body">
    <div class="otp-mask" @click.self="$emit('close')">
      <div
        ref="panelRef"
        class="otp-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="otp-dialog-title"
        data-testid="admin-reset-pw-dialog"
      >
        <header class="otp-head">
          <h3 id="otp-dialog-title">密码已重置</h3>
          <button
            type="button"
            class="btn btn-ghost btn-icon btn-sm otp-close"
            aria-label="关闭"
            @click="$emit('close')"
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round"><path d="M18 6 6 18M6 6l12 12"/></svg>
          </button>
        </header>

        <p class="otp-desc">
          已为玩家 <strong>{{ username }}</strong> 生成一次性新密码，其所有已登录设备已被强制下线。
        </p>
        <p class="otp-warn" role="alert">
          请立即复制并安全转交对方。此密码仅显示这一次，关闭窗口后将无法再次查看。
        </p>

        <div class="otp-row">
          <label for="otp-password-input" class="sr-only">一次性新密码</label>
          <input
            id="otp-password-input"
            ref="inputRef"
            :value="password"
            type="text"
            readonly
            class="input mono otp-input"
            data-testid="admin-reset-pw-value"
            @focus="$event.target.select()"
          />
          <button
            type="button"
            class="btn btn-primary otp-copy"
            data-testid="admin-reset-pw-copy"
            @click="copyPassword"
          >
            {{ copied ? '已复制' : '复制' }}
          </button>
        </div>

        <p v-if="copyFallbackHint" class="otp-hint" role="status">{{ copyFallbackHint }}</p>

        <footer class="otp-foot">
          <button type="button" class="btn btn-primary otp-done" @click="$emit('close')">
            我已保存，关闭
          </button>
        </footer>
      </div>
    </div>
  </Teleport>
</template>

<script setup>
import { ref } from 'vue'
import { useFocusTrap } from '../../composables/useFocusTrap.js'

const props = defineProps({
  username: { type: String, default: '' },
  password: { type: String, required: true },
})

const emit = defineEmits(['close'])

const panelRef = ref(null)
const inputRef = ref(null)
const copied = ref(false)
const copyFallbackHint = ref('')

useFocusTrap(panelRef, {
  onEscape: () => emit('close'),
  initialFocus: () => inputRef.value,
})

async function copyPassword() {
  copied.value = false
  copyFallbackHint.value = ''
  try {
    if (navigator?.clipboard?.writeText) {
      await navigator.clipboard.writeText(props.password)
      copied.value = true
      return
    }
  } catch {
    // 浏览器拒绝剪贴板权限或非安全上下文，降级为选中输入框供手动复制
  }
  inputRef.value?.focus()
  inputRef.value?.select()
  copyFallbackHint.value = '无法自动复制，已为你选中密码，请按 Ctrl+C 或长按复制。'
}
</script>

<style scoped>
.otp-mask {
  position: fixed;
  inset: 0;
  z-index: 1200;
  background: rgba(12, 10, 9, 0.56);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 16px;
}
.otp-dialog {
  width: 100%;
  max-width: 440px;
  background: var(--bg-1);
  border: 1px solid var(--border);
  border-radius: var(--r-lg);
  box-shadow: var(--shadow-lg);
  padding: 20px;
}
.otp-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  margin-bottom: 12px;
}
.otp-head h3 {
  margin: 0;
  font-size: 16px;
  font-weight: 600;
  color: var(--text-primary);
}
.otp-desc {
  margin: 0 0 10px;
  font-size: 14px;
  color: var(--text-secondary);
  line-height: 1.5;
}
.otp-desc strong {
  color: var(--text-primary);
}
.otp-warn {
  margin: 0 0 14px;
  padding: 10px 12px;
  border-radius: var(--r-sm);
  background: color-mix(in srgb, var(--warn) 12%, transparent);
  color: var(--warn-text);
  font-size: 13px;
  line-height: 1.5;
}
.otp-row {
  display: flex;
  gap: 8px;
  align-items: stretch;
}
.otp-input {
  flex: 1;
  min-width: 0;
  font-size: 15px;
  letter-spacing: 0.04em;
  background: var(--bg-2);
  color: var(--text-primary);
}
.otp-copy {
  flex-shrink: 0;
}
.otp-hint {
  margin: 8px 0 0;
  font-size: 12px;
  color: var(--warn-text);
}
.otp-foot {
  display: flex;
  justify-content: flex-end;
  margin-top: 18px;
}
@media (max-width: 768px), (pointer: coarse) {
  .otp-close,
  .otp-copy,
  .otp-done {
    min-height: 44px;
    min-width: 44px;
  }
  .otp-row {
    flex-direction: column;
  }
  .otp-input {
    min-height: 44px;
  }
}
</style>
