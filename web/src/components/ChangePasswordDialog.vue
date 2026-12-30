<template>
  <Teleport to="body">
    <div class="mask" @click.self="onClose">
      <div
        ref="dialogRef"
        class="dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="change-password-title"
      >
        <header class="dh">
          <h3 id="change-password-title">修改密码</h3>
          <button
            type="button"
            class="btn btn-ghost btn-icon btn-sm"
            aria-label="关闭"
            :disabled="busy"
            @click="onClose"
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" aria-hidden="true"><path d="M18 6 6 18M6 6l12 12"/></svg>
          </button>
        </header>

        <form @submit.prevent="submit" class="form" novalidate>
          <div>
            <label class="label" for="cp-current">当前密码</label>
            <input
              id="cp-current"
              v-model="currentPassword"
              class="input"
              type="password"
              autocomplete="current-password"
              required
            />
          </div>
          <div>
            <label class="label" for="cp-new">新密码</label>
            <input
              id="cp-new"
              v-model="newPassword"
              class="input"
              type="password"
              autocomplete="new-password"
              aria-describedby="cp-new-hint"
              placeholder="至少 8 位，不能全是空格"
              required
            />
            <p id="cp-new-hint" class="field-hint">至少 8 位字符，不能全是空格，且不能与当前密码相同</p>
          </div>
          <div>
            <label class="label" for="cp-confirm">确认新密码</label>
            <input
              id="cp-confirm"
              v-model="confirmPassword"
              class="input"
              type="password"
              autocomplete="new-password"
              required
            />
          </div>

          <div v-if="error" class="err" role="alert">{{ error }}</div>
          <div v-if="success" class="ok" role="status" aria-live="polite">密码已更新，其他设备已退出登录</div>

          <footer class="df">
            <button type="button" class="btn" :disabled="busy" @click="onClose">取消</button>
            <button
              type="submit"
              class="btn btn-primary"
              :disabled="busy || !currentPassword || !newPassword || !confirmPassword"
            >
              {{ busy ? '保存中…' : '保存' }}
            </button>
          </footer>
        </form>
      </div>
    </div>
  </Teleport>
</template>

<script setup>
import { onBeforeUnmount, ref } from 'vue'
import { api } from '../api/client.js'
import { useToast } from '../composables/useDialog.js'
import { useFocusTrap } from '../composables/useFocusTrap.js'

const emit = defineEmits(['close'])
const toast = useToast()

const dialogRef = ref(null)
const currentPassword = ref('')
const newPassword = ref('')
const confirmPassword = ref('')
const error = ref('')
const success = ref(false)
const busy = ref(false)
let closeTimer = null

function onClose() {
  if (busy.value) return
  emit('close')
}

useFocusTrap(dialogRef, {
  onEscape: onClose,
})

async function submit() {
  error.value = ''
  success.value = false
  if (!currentPassword.value) {
    error.value = '请输入当前密码'
    return
  }
  if (newPassword.value.length < 8 || newPassword.value.trim().length === 0) {
    error.value = '新密码至少 8 位，且不能全是空格'
    return
  }
  if (newPassword.value === currentPassword.value) {
    error.value = '新密码不能与当前密码相同'
    return
  }
  if (newPassword.value !== confirmPassword.value) {
    error.value = '两次输入的新密码不一致'
    return
  }
  busy.value = true
  try {
    await api.changePassword(currentPassword.value, newPassword.value)
    success.value = true
    toast.success('密码已更新，其他设备已退出登录')
    closeTimer = setTimeout(() => {
      closeTimer = null
      emit('close')
    }, 900)
  } catch (err) {
    error.value = err?.message || '修改失败，请稍后重试'
  } finally {
    busy.value = false
  }
}

onBeforeUnmount(() => {
  if (closeTimer !== null) {
    clearTimeout(closeTimer)
    closeTimer = null
  }
})
</script>

<style scoped>
.mask {
  position: fixed; inset: 0;
  background: rgba(15, 23, 42, 0.38);
  backdrop-filter: blur(6px);
  -webkit-backdrop-filter: blur(6px);
  z-index: 300;
  display: flex; align-items: center; justify-content: center;
  padding: 20px;
  animation: fadeIn 0.18s var(--ease-out);
}
@keyframes fadeIn { from { opacity: 0; } to { opacity: 1; } }

.dialog {
  width: 100%;
  max-width: 420px;
  padding: 24px;
  background: var(--bg-1);
  border: 1px solid var(--border);
  border-radius: var(--r-lg);
  box-shadow: var(--shadow-lg);
  animation: popIn 0.2s var(--ease-spring);
}
@keyframes popIn { from { opacity: 0; transform: scale(0.97); } to { opacity: 1; transform: scale(1); } }

.dh { display: flex; justify-content: space-between; align-items: center; margin-bottom: 18px; }
.dh h3 { margin: 0; font-size: 17px; font-weight: 600; }

.form { display: flex; flex-direction: column; gap: 14px; }
.field-hint {
  margin: 5px 0 0;
  font-size: 12px;
  color: var(--text-tertiary);
  line-height: 1.4;
}

.err {
  padding: 10px 12px;
  border-radius: var(--r-md);
  background: color-mix(in srgb, var(--error) 10%, transparent);
  border: 1px solid color-mix(in srgb, var(--error) 30%, transparent);
  color: var(--error-text, var(--error));
  font-size: 13px;
  text-align: center;
}
.ok {
  padding: 10px 12px;
  border-radius: var(--r-md);
  background: color-mix(in srgb, var(--success) 10%, transparent);
  border: 1px solid color-mix(in srgb, var(--success) 30%, transparent);
  color: var(--success-text, var(--success));
  font-size: 13px;
  text-align: center;
}

.df { display: flex; gap: 8px; justify-content: flex-end; margin-top: 6px; }
</style>
