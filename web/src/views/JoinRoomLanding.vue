<template>
  <main class="join-landing container">
    <!-- Auto-joining state -->
    <section v-if="phase === 'joining'" class="join-card panel-card" aria-live="polite">
      <div class="join-badge">联机邀请 · 一起来玩</div>
      <div class="spinner" aria-hidden="true"></div>
      <h1 class="join-title">正在进入房间 {{ normalizedCode }}…</h1>
      <p class="join-sub">好友邀你一起玩，免装客户端马上开局</p>
    </section>

    <!-- Password required state -->
    <section v-else-if="phase === 'password'" class="join-card panel-card">
      <div class="join-badge">联机邀请 · 需验证密码</div>
      <h1 class="join-title">好友邀你一起玩 · 房间 {{ normalizedCode }}</h1>
      <p class="join-sub">这个房间设置了联机密码，输入密码即可直接进房当 2P</p>

      <form class="join-form" @submit.prevent="onSubmitPassword">
        <div>
          <label class="label" for="join-room-pw">房间密码</label>
          <input
            id="join-room-pw"
            v-model="password"
            type="password"
            class="input"
            data-testid="join-landing-password"
            placeholder="请输入好友分享的房间密码"
            autocomplete="off"
            autofocus
          />
        </div>

        <div v-if="passwordError" class="err" role="alert">
          {{ passwordError }}
        </div>

        <button
          type="submit"
          class="btn btn-primary btn-lg join-submit"
          data-testid="join-landing-submit"
          :disabled="submitting || !password"
        >
          {{ submitting ? '正在进房…' : '进入房间一起玩' }}
        </button>
      </form>
    </section>

    <!-- Closed / Not Found state -->
    <section
      v-else
      class="join-card panel-card"
      data-testid="join-landing-closed"
    >
      <div class="join-badge join-badge--muted">房间已结束</div>
      <h1 class="join-title">这个房间已经结束啦</h1>
      <p class="join-sub">
        房间 <span v-if="normalizedCode" class="mono">{{ normalizedCode }}</span> 可能已经关闭，不妨快速找个热闹房间一起玩，或挑一款经典游戏自己开房！
      </p>

      <div class="closed-actions">
        <button
          type="button"
          class="btn btn-primary btn-lg"
          data-testid="join-landing-quick-match"
          :disabled="matching"
          @click="onQuickMatch"
        >
          {{ matching ? '正在寻找房间…' : '⚡ 快速找个房间一起玩' }}
        </button>
        <router-link to="/" class="btn btn-lg">
          浏览全部游戏
        </router-link>
      </div>
    </section>
  </main>
</template>

<script setup>
import { ref, computed, watch, onMounted } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api } from '../api/client.js'

const props = defineProps({
  code: { type: String, default: '' },
})

const route = useRoute()
const router = useRouter()

const normalizedCode = computed(() =>
  String(route?.params?.code ?? props.code ?? '')
    .trim()
    .toUpperCase(),
)

const phase = ref('joining') // 'joining' | 'password' | 'closed'
const password = ref('')
const passwordError = ref('')
const submitting = ref(false)
const matching = ref(false)

function persistRoomPassword(roomCode, pw) {
  if (!pw || !roomCode) return
  try {
    if (typeof sessionStorage !== 'undefined' && typeof sessionStorage?.setItem === 'function') {
      sessionStorage.setItem(`room:${roomCode}:pw`, pw)
    }
  } catch {}
}

async function navigateReplace(target) {
  if (typeof router?.replace === 'function') {
    return await router.replace(target)
  }
  if (typeof router?.push === 'function') {
    return await router.push(target)
  }
}

async function attemptJoin(pw = '') {
  const code = normalizedCode.value
  if (!code) {
    phase.value = 'closed'
    return
  }

  const isPasswordRetry = phase.value === 'password'
  if (isPasswordRetry) {
    submitting.value = true
    passwordError.value = ''
  } else {
    phase.value = 'joining'
  }

  try {
    const res = pw ? await api.roomJoin(code, pw) : await api.roomJoin(code)
    const room = res?.room || res
    const targetCode = room?.code || code
    if (pw) {
      persistRoomPassword(targetCode, pw)
    }
    await navigateReplace({
      path: `/play/${room.romId}`,
      query: { room: targetCode },
    })
  } catch (err) {
    if (err?.status === 401 && err?.data?.needsPassword) {
      if (isPasswordRetry) {
        passwordError.value = err?.data?.error || err?.message || '房间密码不正确，请确认后再试'
      }
      phase.value = 'password'
    } else {
      phase.value = 'closed'
    }
  } finally {
    submitting.value = false
  }
}

async function onSubmitPassword() {
  if (!password.value || submitting.value) return
  await attemptJoin(password.value)
}

async function onQuickMatch() {
  if (matching.value) return
  matching.value = true
  try {
    const res = await api.roomQuickMatch()
    const matched = res?.room || res
    if (matched?.romId != null && matched?.code) {
      await navigateReplace({
        path: `/play/${matched.romId}`,
        query: { room: matched.code },
      })
    } else {
      await navigateReplace('/rooms')
    }
  } catch {
    await navigateReplace('/rooms')
  } finally {
    matching.value = false
  }
}

watch(normalizedCode, (next, prev) => {
  if (next && next !== prev) {
    password.value = ''
    passwordError.value = ''
    attemptJoin()
  }
})

onMounted(() => {
  attemptJoin()
})
</script>

<style scoped>
.join-landing {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  padding-top: 40px;
  padding-bottom: 48px;
}

.join-card {
  width: 100%;
  max-width: 440px;
  padding: 32px 28px;
  background: var(--bg-elevated, var(--bg-1));
  border: 1px solid var(--border);
  border-radius: var(--r-lg);
  box-shadow: var(--shadow-md);
  text-align: center;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 12px;
}

.join-badge {
  display: inline-flex;
  align-items: center;
  padding: 3px 10px;
  border-radius: var(--r-pill);
  font-size: 12px;
  font-weight: 600;
  background: var(--accent-soft);
  color: var(--accent);
}

.join-badge--muted {
  background: var(--bg-3);
  color: var(--text-tertiary);
}

.spinner {
  width: 28px;
  height: 28px;
  margin: 6px 0 2px;
  border-radius: 50%;
  border: 2.5px solid var(--border-strong);
  border-top-color: var(--accent);
  animation: spin 0.75s linear infinite;
}
@keyframes spin { to { transform: rotate(360deg); } }

.join-title {
  margin: 0;
  font-size: 20px;
  font-weight: 700;
  color: var(--text-primary);
  line-height: 1.35;
}

.join-sub {
  margin: 0;
  font-size: 13.5px;
  color: var(--text-secondary);
  line-height: 1.6;
}

.join-form {
  width: 100%;
  margin-top: 8px;
  display: flex;
  flex-direction: column;
  gap: 14px;
  text-align: left;
}

.join-submit {
  width: 100%;
}

.err {
  padding: 10px 12px;
  border-radius: var(--r-md);
  background: color-mix(in srgb, var(--error) 10%, transparent);
  border: 1px solid color-mix(in srgb, var(--error) 30%, transparent);
  color: var(--error);
  font-size: 13px;
  text-align: center;
}

.closed-actions {
  width: 100%;
  margin-top: 10px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.closed-actions .btn {
  width: 100%;
}
</style>
