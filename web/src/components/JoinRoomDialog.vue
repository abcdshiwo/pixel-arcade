<template>
  <Teleport to="body">
    <div class="mask" @click.self="onClose">
      <div
        ref="dialogRef"
        class="dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="join-room-title"
      >
        <header class="dh">
          <h3 id="join-room-title">加入房间</h3>
          <button
            type="button"
            class="btn btn-ghost btn-icon btn-sm close-btn"
            aria-label="关闭"
            :disabled="busy"
            @click="onClose"
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" aria-hidden="true"><path d="M18 6 6 18M6 6l12 12"/></svg>
          </button>
        </header>

        <form class="form" @submit.prevent="submit" novalidate>
          <div v-if="room" class="room-card">
            <div class="room-name">{{ room.name }}</div>
            <div class="room-meta">
              <span>房主 @{{ room.hostUsername }}</span>
              <span v-if="room.romTitle">·</span>
              <span v-if="room.romTitle">{{ room.romTitle }}</span>
            </div>
          </div>
          <div v-else>
            <label class="label" for="join-dialog-code">房间码</label>
            <input
              id="join-dialog-code"
              v-model="code"
              class="input code-input"
              placeholder="输入 6 位房间码（可直接粘贴）"
              maxlength="12"
              autocomplete="off"
              required
            />
          </div>

          <div v-if="needsPassword || forcePassword">
            <label class="label" for="join-dialog-password">房间密码</label>
            <input
              id="join-dialog-password"
              ref="passwordInputRef"
              v-model="password"
              class="input"
              type="password"
              placeholder="请输入房间密码"
              autocomplete="off"
              autofocus
              required
            />
          </div>

          <div v-if="error" class="err" role="alert">{{ error }}</div>

          <div v-if="needsLogin" class="login-cta">
            <router-link :to="loginHref" class="btn btn-primary">去登录 / 注册</router-link>
          </div>

          <footer class="df">
            <button type="button" class="btn" :disabled="busy" @click="onClose">取消</button>
            <button
              type="submit"
              class="btn btn-primary"
              :disabled="busy || (!cleanCode && !room)"
            >
              {{ busy ? '加入中…' : '加入房间' }}
            </button>
          </footer>
        </form>
      </div>
    </div>
  </Teleport>
</template>

<script setup>
import { computed, nextTick, ref } from 'vue'
import { api } from '../api/client.js'
import { useFocusTrap } from '../composables/useFocusTrap.js'
import { safeSetItem } from '../utils/safeStorage.js'

const props = defineProps({
  room: { type: Object, default: null },
  forcePassword: { type: Boolean, default: false },
})
const emit = defineEmits(['close', 'joined'])

const dialogRef = ref(null)
const passwordInputRef = ref(null)
const code = ref(props.room?.code || '')
const password = ref('')
const needsPassword = ref(Boolean(props.room?.hasPassword))
const error = ref('')
const needsLogin = ref(false)
const busy = ref(false)

const cleanCode = computed(() =>
  String(props.room?.code || code.value || '')
    .replace(/[^a-zA-Z0-9]/g, '')
    .toUpperCase(),
)

const loginHref = computed(() => {
  const target = cleanCode.value ? `/join/${encodeURIComponent(cleanCode.value)}` : '/rooms'
  return `/auth?redirect=${encodeURIComponent(target)}`
})

function onClose() {
  if (busy.value) return
  emit('close')
}

useFocusTrap(dialogRef, {
  onEscape: onClose,
})

function mapJoinError(err, submittedPassword) {
  const errCode = err?.code || err?.data?.code || ''
  if (errCode === 'bad_room_password') {
    return { message: err?.message || '密码不正确，请确认后再试', promptPassword: true, login: false }
  }
  if (errCode === 'room_password_required') {
    return { message: '此房间需要密码，请输入好友分享的密码', promptPassword: true, login: false }
  }
  if (err?.status === 401 && err?.data?.needsPassword) {
    return {
      message: submittedPassword
        ? (err?.data?.error || err?.message || '密码不正确，请确认后再试')
        : '此房间需要密码，请输入好友分享的密码',
      promptPassword: true,
      login: false,
    }
  }
  if (errCode === 'guest_play_disabled') {
    return { message: '当前需先登录才能加入房间，登录后将自动回到这里', promptPassword: false, login: true }
  }
  if (errCode === 'room_closed' || err?.status === 410) {
    return { message: '这个房间已经结束啦', promptPassword: false, login: false }
  }
  if (errCode === 'room_not_found' || err?.status === 404) {
    return { message: `未找到房间 ${cleanCode.value}，请核对房间码是否正确`, promptPassword: false, login: false }
  }
  if (errCode === 'too_many_connections' || errCode === 'room_full' || err?.status === 409) {
    return { message: err?.message || '房间人数已满或连接数过多，请稍后再试', promptPassword: false, login: false }
  }
  if (errCode === 'rate_limited' || err?.status === 429) {
    return { message: '操作太频繁啦，请稍等一会儿再试', promptPassword: false, login: false }
  }
  if (errCode === 'netplay_disabled') {
    return { message: '管理员已关闭联机功能', promptPassword: false, login: false }
  }
  if (errCode === 'timeout') {
    return { message: '连接超时，请检查网络后重试', promptPassword: false, login: false }
  }
  if (errCode === 'network_error' || err?.status === 0) {
    return { message: '网络连接失败，请检查网络后重试', promptPassword: false, login: false }
  }
  return { message: err?.message || '加入失败，请稍后重试', promptPassword: false, login: false }
}

async function submit() {
  if (busy.value) return
  error.value = ''
  needsLogin.value = false
  const roomCode = cleanCode.value
  if (!roomCode) {
    error.value = '请输入房间码'
    return
  }
  const submittedPw = password.value
  if ((needsPassword.value || props.forcePassword) && !submittedPw) {
    error.value = '请输入房间密码'
    return
  }

  busy.value = true
  try {
    const res = await api.roomJoin(roomCode, submittedPw)
    const room = res?.room || res
    const ticket = res?.ticket || ''
    const targetCode = String(room?.code || roomCode).trim().toUpperCase()
    if (ticket) {
      safeSetItem('session', `room:${targetCode}:ticket`, ticket)
    }
    if (submittedPw) {
      safeSetItem('session', `room:${targetCode}:pw`, submittedPw)
    }
    emit('joined', { ...room, code: targetCode }, { ticket })
  } catch (err) {
    const mapped = mapJoinError(err, submittedPw)
    error.value = mapped.message
    needsLogin.value = mapped.login
    if (mapped.promptPassword) {
      needsPassword.value = true
      await nextTick()
      try {
        passwordInputRef.value?.focus()
        passwordInputRef.value?.select?.()
      } catch {}
    }
  } finally {
    busy.value = false
  }
}
</script>

<style scoped>
.mask {
  position: fixed;
  inset: 0;
  background: rgba(15, 23, 42, 0.38);
  backdrop-filter: blur(6px);
  -webkit-backdrop-filter: blur(6px);
  z-index: 300;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 16px;
  animation: fadeIn 0.18s var(--ease-out);
}
@keyframes fadeIn { from { opacity: 0; } to { opacity: 1; } }

.dialog {
  width: 100%;
  max-width: 420px;
  max-height: 92dvh;
  overflow-y: auto;
  padding: 24px;
  background: var(--bg-1);
  border: 1px solid var(--border);
  border-radius: var(--r-lg);
  box-shadow: var(--shadow-lg);
  animation: popIn 0.2s var(--ease-spring);
}
@keyframes popIn { from { opacity: 0; transform: scale(0.97); } to { opacity: 1; transform: scale(1); } }

.dh { display: flex; justify-content: space-between; align-items: center; margin-bottom: 18px; gap: 10px; }
.dh h3 { margin: 0; font-size: 17px; font-weight: 600; }

.form { display: flex; flex-direction: column; gap: 14px; }

.code-input {
  text-transform: uppercase;
  font-family: var(--font-mono);
  letter-spacing: 0.06em;
}

.room-card {
  padding: 14px 16px;
  background: var(--bg-2);
  border: 1px solid var(--border);
  border-radius: var(--r-md);
}
.room-name { font-size: 15px; font-weight: 600; color: var(--text-primary); margin-bottom: 4px; overflow-wrap: anywhere; }
.room-meta { display: flex; gap: 6px; font-size: 12px; color: var(--text-tertiary); flex-wrap: wrap; }

.err {
  padding: 10px 12px;
  border-radius: var(--r-md);
  background: color-mix(in srgb, var(--error) 10%, transparent);
  border: 1px solid color-mix(in srgb, var(--error) 30%, transparent);
  color: var(--error-text, var(--error));
  font-size: 13px;
  text-align: center;
}
.login-cta {
  display: flex;
  justify-content: center;
}
.df { display: flex; gap: 8px; justify-content: flex-end; margin-top: 6px; flex-wrap: wrap; }

@media (max-width: 768px), (pointer: coarse) {
  .dialog { padding: 18px 16px; }
  .close-btn { min-width: 44px; min-height: 44px; }
  .df .btn,
  .login-cta .btn { min-height: 44px; }
}
</style>
