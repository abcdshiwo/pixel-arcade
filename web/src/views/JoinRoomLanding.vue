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
    <section v-else-if="phase === 'password'" class="join-card panel-card" data-testid="join-landing-password-view">
      <div class="join-badge">联机邀请 · 需验证密码</div>
      <h1 class="join-title">好友邀你一起玩 · 房间 {{ normalizedCode }}</h1>
      <p class="join-sub">这个房间设置了联机密码，输入密码即可直接进房一起玩</p>

      <form class="join-form" @submit.prevent="onSubmitPassword" novalidate>
        <div>
          <label class="label" for="join-room-pw">房间密码</label>
          <input
            id="join-room-pw"
            ref="passwordInputRef"
            v-model="password"
            type="password"
            class="input"
            data-testid="join-landing-password"
            placeholder="请输入好友分享的房间密码"
            autocomplete="off"
            autofocus
          />
        </div>

        <div v-if="passwordError" class="err" role="alert" data-testid="join-landing-password-error">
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

    <!-- Guest play disabled state -->
    <section
      v-else-if="phase === 'guest_disabled'"
      class="join-card panel-card"
      data-testid="join-landing-guest-disabled"
    >
      <div class="join-badge">联机邀请 · 需要登录</div>
      <h1 class="join-title">登录后即可进入房间 {{ normalizedCode }}</h1>
      <p class="join-sub">当前站点已关闭游客进房，免费注册或登录后会自动回到这个房间和好友一起玩。</p>

      <div class="closed-actions">
        <router-link :to="loginHref" class="btn btn-primary btn-lg" data-testid="join-landing-login">
          去登录 / 注册
        </router-link>
        <router-link to="/" class="btn btn-lg">
          浏览全部游戏
        </router-link>
      </div>
    </section>

    <!-- Not found state -->
    <section
      v-else-if="phase === 'not_found'"
      class="join-card panel-card"
      data-testid="join-landing-not-found"
    >
      <div class="join-badge join-badge--muted">未找到房间</div>
      <h1 class="join-title">没有找到房间 {{ normalizedCode || '' }}</h1>
      <p class="join-sub">
        请核对房间码有没有输错，或者让好友重新发一下邀请链接。
      </p>

      <p v-if="quickMatchNotice" class="inline-notice" role="status" data-testid="join-landing-quick-notice">
        {{ quickMatchNotice }}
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
        <router-link to="/rooms" class="btn btn-lg">去联机大厅</router-link>
        <router-link to="/" class="btn btn-lg">浏览全部游戏</router-link>
      </div>
    </section>

    <!-- Transient / rate limit / network / full / disabled error state -->
    <section
      v-else-if="phase === 'error'"
      class="join-card panel-card"
      data-testid="join-landing-error"
    >
      <div class="join-badge join-badge--error">暂时无法加入</div>
      <h1 class="join-title">{{ errorTitle }}</h1>
      <p class="join-sub" role="alert">{{ errorMessage }}</p>

      <div class="closed-actions">
        <button
          type="button"
          class="btn btn-primary btn-lg"
          data-testid="join-landing-retry"
          @click="attemptJoin()"
        >
          重试
        </button>
        <router-link to="/rooms" class="btn btn-lg">去联机大厅</router-link>
        <router-link to="/" class="btn btn-lg">浏览全部游戏</router-link>
      </div>
    </section>

    <!-- Closed room state -->
    <section
      v-else
      class="join-card panel-card"
      data-testid="join-landing-closed"
    >
      <div class="join-badge join-badge--muted">房间已结束</div>
      <h1 class="join-title">这个房间已经结束啦</h1>
      <p class="join-sub">
        房间 <span v-if="normalizedCode" class="mono">{{ normalizedCode }}</span> 已经关闭，不妨快速找个空位房间一起玩，或挑一款经典游戏自己开房！
      </p>

      <p v-if="quickMatchNotice" class="inline-notice" role="status" data-testid="join-landing-quick-notice">
        {{ quickMatchNotice }}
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
        <router-link to="/rooms" class="btn btn-lg">去联机大厅</router-link>
        <router-link to="/" class="btn btn-lg">浏览全部游戏</router-link>
      </div>
    </section>
  </main>
</template>

<script setup>
import { ref, computed, watch, nextTick, onMounted, onBeforeUnmount } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api } from '../api/client.js'
import {
  clearRoomReserveToken,
  consumeRoomJoinCache,
  persistRoomJoinHandoff,
  readRoomReserveToken,
  readRoomTicket,
} from '../utils/roomTicket.js'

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

const loginHref = computed(() => {
  const target = normalizedCode.value ? `/join/${encodeURIComponent(normalizedCode.value)}` : '/rooms'
  return `/auth?redirect=${encodeURIComponent(target)}`
})

const phase = ref('joining') // 'joining' | 'password' | 'guest_disabled' | 'not_found' | 'closed' | 'error'
const password = ref('')
const passwordError = ref('')
const passwordInputRef = ref(null)
const errorTitle = ref('暂时无法加入房间')
const errorMessage = ref('')
const quickMatchNotice = ref('')
const submitting = ref(false)
const matching = ref(false)

let joinEpoch = 0
let matchEpoch = 0

function persistRoomCredentials(roomCode, { room = null, ticket = '', pw = '', reserveToken = '' } = {}) {
  persistRoomJoinHandoff(roomCode, { room, ticket, pw, reserveToken })
}

async function navigateReplace(target) {
  if (typeof router?.replace === 'function') {
    return await router.replace(target)
  }
  if (typeof router?.push === 'function') {
    return await router.push(target)
  }
}

function classifyJoinError(err) {
  const code = err?.code || err?.data?.code || ''
  if (code === 'bad_room_password') {
    return { kind: 'password_wrong', message: err?.message || '密码不正确，请确认后再试' }
  }
  if (code === 'room_password_required') {
    return { kind: 'password_needed', message: '此房间需要密码，请输入好友分享的密码' }
  }
  if (err?.status === 401 && err?.data?.needsPassword) {
    return { kind: 'password_prompt', message: err?.data?.error || err?.message || '房间密码不正确，请确认后再试' }
  }
  if (code === 'guest_play_disabled') {
    return { kind: 'guest_disabled', message: '请先登录后再加入房间' }
  }
  if (code === 'room_closed' || err?.status === 410) {
    return { kind: 'closed', message: '这个房间已经结束啦' }
  }
  if (code === 'room_not_found' || err?.status === 404) {
    return { kind: 'not_found', message: '未找到该房间，请核对房间码是否正确' }
  }
  if (code === 'too_many_connections' || code === 'room_full' || err?.status === 409) {
    return { kind: 'error', title: '房间人数已满', message: err?.message || '当前房间已满或连接数过多，请稍后再试' }
  }
  if (code === 'rate_limited' || err?.status === 429) {
    return { kind: 'error', title: '操作过于频繁', message: '尝试次数太多啦，请稍等一会儿再重试' }
  }
  if (code === 'netplay_disabled') {
    return { kind: 'error', title: '联机功能已关闭', message: '管理员已关闭联机功能，暂时无法加入房间' }
  }
  if (code === 'timeout') {
    return { kind: 'error', title: '连接超时', message: '请求超时，请检查网络后点击重试' }
  }
  if (code === 'network_error' || err?.status === 0) {
    return { kind: 'error', title: '网络连接失败', message: '当前网络不可用，请检查网络后点击重试' }
  }
  return { kind: 'error', title: '暂时无法加入房间', message: err?.message || '服务暂时开小差了，请稍后重试' }
}

async function attemptJoin(pw = '') {
  const code = normalizedCode.value
  const epoch = ++joinEpoch
  quickMatchNotice.value = ''

  if (!code) {
    phase.value = 'not_found'
    return
  }

  const isPasswordRetry = phase.value === 'password'
  if (!isPasswordRetry && !pw) {
    const cached = consumeRoomJoinCache(code)
    const cachedTicket = cached?.ticket || readRoomTicket(code)
    if (cached?.room?.romId != null && cachedTicket) {
      persistRoomCredentials(cached.room.code || code, { room: cached.room, ticket: cachedTicket })
      await navigateReplace({
        path: `/play/${cached.room.romId}`,
        query: { room: String(cached.room.code || code).trim().toUpperCase() },
      })
      return
    }
  }
  if (isPasswordRetry) {
    submitting.value = true
    passwordError.value = ''
  } else {
    phase.value = 'joining'
    errorMessage.value = ''
  }

  try {
    const reserveToken = readRoomReserveToken(code)
    const res = reserveToken
      ? await api.roomJoin(code, pw || '', { reserveToken })
      : (pw ? await api.roomJoin(code, pw) : await api.roomJoin(code))
    if (epoch !== joinEpoch) return
    if (reserveToken) clearRoomReserveToken(code)
    const room = res?.room || res
    const ticket = res?.ticket || ''
    const targetCode = String(room?.code || code).trim().toUpperCase()
    persistRoomCredentials(targetCode, { room, ticket, pw })
    await navigateReplace({
      path: `/play/${room.romId}`,
      query: { room: targetCode },
    })
  } catch (err) {
    if (epoch !== joinEpoch) return
    const info = classifyJoinError(err)
    if (info.kind === 'password_wrong' || info.kind === 'password_needed' || info.kind === 'password_prompt') {
      if (isPasswordRetry || info.kind === 'password_wrong') {
        passwordError.value = info.message
      }
      phase.value = 'password'
      await nextTick()
      try {
        passwordInputRef.value?.focus()
        if (passwordError.value) passwordInputRef.value?.select?.()
      } catch {}
    } else if (isPasswordRetry && info.kind === 'error') {
      // Keep user in password view on transient rate-limit / network error
      passwordError.value = info.message
    } else if (info.kind === 'guest_disabled') {
      phase.value = 'guest_disabled'
    } else if (info.kind === 'closed') {
      phase.value = 'closed'
    } else if (info.kind === 'not_found') {
      phase.value = 'not_found'
    } else {
      errorTitle.value = info.title
      errorMessage.value = info.message
      phase.value = 'error'
    }
  } finally {
    if (epoch === joinEpoch) {
      submitting.value = false
    }
  }
}

async function onSubmitPassword() {
  if (!password.value || submitting.value) return
  await attemptJoin(password.value)
}

async function onQuickMatch() {
  if (matching.value) return
  const epoch = ++matchEpoch
  matching.value = true
  quickMatchNotice.value = ''
  try {
    const res = await api.roomQuickMatch()
    if (epoch !== matchEpoch) return
    const matched = res?.room || res
    const targetCode = String(matched?.code || '').trim().toUpperCase()
    if (matched?.romId != null && targetCode) {
      persistRoomCredentials(targetCode, {
        room: matched,
        ticket: res?.ticket || '',
        reserveToken: res?.reserveToken || '',
      })
      await navigateReplace({
        path: `/play/${matched.romId}`,
        query: { room: targetCode },
      })
    } else {
      quickMatchNotice.value = '当前暂无在线缺 2P 的公开房间，可以去联机大厅看看或自己开一间'
    }
  } catch (err) {
    if (epoch !== matchEpoch) return
    const code = err?.code || err?.data?.code || ''
    if (code === 'no_vacant_room' || err?.status === 404) {
      quickMatchNotice.value = '当前暂无在线缺 2P 的公开房间，可以去联机大厅看看或自己开一间'
    } else if (code === 'guest_play_disabled') {
      phase.value = 'guest_disabled'
    } else if (code === 'netplay_disabled') {
      quickMatchNotice.value = '管理员已关闭联机功能'
    } else if (code === 'rate_limited' || err?.status === 429) {
      quickMatchNotice.value = '操作太频繁啦，请稍等一会儿再试'
    } else if (code === 'timeout') {
      quickMatchNotice.value = '请求超时，请检查网络后重试'
    } else if (code === 'network_error' || err?.status === 0) {
      quickMatchNotice.value = '网络连接失败，请检查网络后重试'
    } else {
      quickMatchNotice.value = err?.message || '寻找房间失败，请稍后重试'
    }
  } finally {
    if (epoch === matchEpoch) {
      matching.value = false
    }
  }
}

watch(normalizedCode, (next, prev) => {
  if (next && next !== prev) {
    password.value = ''
    passwordError.value = ''
    quickMatchNotice.value = ''
    attemptJoin()
  }
})

onMounted(() => {
  attemptJoin()
})

onBeforeUnmount(() => {
  joinEpoch += 1
  matchEpoch += 1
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
  color: var(--text-secondary);
}

.join-badge--error {
  background: color-mix(in srgb, var(--error) 12%, transparent);
  color: var(--error-text, var(--error));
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
  overflow-wrap: anywhere;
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
  color: var(--error-text, var(--error));
  font-size: 13px;
  text-align: center;
}

.inline-notice {
  width: 100%;
  margin: 4px 0 0;
  padding: 10px 12px;
  border-radius: var(--r-md);
  background: var(--accent-soft);
  border: 1px solid var(--accent-ring);
  color: var(--text-primary);
  font-size: 13px;
  line-height: 1.5;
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

@media (max-width: 480px) {
  .join-landing {
    padding-top: 20px;
    padding-bottom: 32px;
  }
  .join-card {
    padding: 24px 18px;
  }
}
</style>
